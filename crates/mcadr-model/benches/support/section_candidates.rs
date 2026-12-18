//! D487 research prototype for selecting faces whose model-space AABB intersects x = offset.
//! This is only an AABB candidate prefilter for benchmarks and integration tests; it is not
//! part of `mcadr-brep`, section construction, visibility or drawing layout.

use mcadr_brep::{Body, Ix};
use mcadr_math::Rigid;

/// Face indices whose model-space AABB intersects the closed interval `lo.x <= offset <= hi.x`,
/// found by a full sequential traversal of `Body::faces` and recomputing `face_bounds` for
/// every face on every call. The result is in ascending face-index order.
pub fn face_x_candidates_full(body: &Body, offset: f64) -> Vec<Ix> {
    let mut candidates = Vec::new();
    for (index, _) in body.faces().iter().enumerate() {
        let (lo, hi) = body.face_bounds(index as Ix, &Rigid::IDENTITY);
        if lo.x <= offset && offset <= hi.x {
            candidates.push(index as Ix);
        }
    }
    candidates
}

/// Prepared X intervals of all faces in face-index order; `face_bounds` is computed once.
pub fn face_x_intervals(body: &Body) -> Vec<[f64; 2]> {
    body.faces()
        .iter()
        .enumerate()
        .map(|(index, _)| {
            let (lo, hi) = body.face_bounds(index as Ix, &Rigid::IDENTITY);
            [lo.x, hi.x]
        })
        .collect()
}

/// Linear face-index-order selection over prepared X intervals with the closed predicate.
pub fn linear_x_candidates(intervals: &[[f64; 2]], offset: f64) -> Vec<Ix> {
    let mut candidates = Vec::new();
    for (index, &[lo, hi]) in intervals.iter().enumerate() {
        if lo <= offset && offset <= hi {
            candidates.push(index as Ix);
        }
    }
    candidates
}

/// Deterministic interval index over prepared face AABBs along X. Building sorts the intervals
/// by `(lo, hi, face index)` and stores segment maxima of `hi`; queries return face indices in
/// ascending order.
pub struct FaceXIndex {
    lows: Vec<f64>,
    order: Vec<Ix>,
    max_highs: Vec<f64>,
    leaf_count: usize,
}

impl FaceXIndex {
    /// Build the index from already prepared intervals without recalculating `face_bounds`.
    pub fn from_intervals(intervals: &[[f64; 2]]) -> Self {
        let mut ordered: Vec<_> = intervals.iter().enumerate().map(|(index, &[lo, hi])| (lo, hi, index as Ix)).collect();
        ordered.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)).then_with(|| a.2.cmp(&b.2)));
        let leaf_count = ordered.len().next_power_of_two().max(1);
        let mut max_highs = vec![f64::NEG_INFINITY; 2 * leaf_count];
        let mut lows = Vec::with_capacity(ordered.len());
        let mut order = Vec::with_capacity(ordered.len());
        for (slot, (lo, hi, face)) in ordered.into_iter().enumerate() {
            lows.push(lo);
            order.push(face);
            max_highs[leaf_count + slot] = hi;
        }
        for node in (1..leaf_count).rev() {
            max_highs[node] = max_highs[2 * node].max(max_highs[2 * node + 1]);
        }
        Self { lows, order, max_highs, leaf_count }
    }

    /// Face indices whose prepared interval contains `offset` along X, sorted by face index.
    pub fn candidates(&self, offset: f64) -> Vec<Ix> {
        let end = self.lows.partition_point(|&lo| lo <= offset);
        if end == 0 {
            return Vec::new();
        }
        let mut candidates = Vec::new();
        let mut stack = vec![(1usize, 0usize, self.leaf_count)];
        while let Some((node, left, right)) = stack.pop() {
            if left >= end || self.max_highs[node] < offset {
                continue;
            }
            if right - left == 1 {
                if self.max_highs[node] >= offset {
                    candidates.push(self.order[left]);
                }
                continue;
            }
            let middle = left + (right - left) / 2;
            stack.push((2 * node + 1, middle, right));
            stack.push((2 * node, left, middle));
        }
        candidates.sort_unstable();
        candidates
    }
}
