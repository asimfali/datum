//! Analytical sections of stepped parts with parallel cylindrical walls.
use crate::{Body, BrepError, Ix, Surface};
use mcadr_math::{Sign, Vec2, orient2d};

fn ambiguous() -> BrepError {
    BrepError::Degenerate("ambiguous or tangent cylindrical section".into())
}

impl Body {
    /// Intersect with z = offset, returning implicit closed rings in model XY.
    /// Supports Y-axis cylinders bounded by circular rims on transverse caps.
    /// An empty result means the plane missed the part.
    pub fn cylindrical_section_xy(&self, offset: f64) -> Result<Vec<Vec<Vec2>>, BrepError> {
        if !offset.is_finite() {
            return Err(ambiguous());
        }
        let unsupported = || BrepError::Unsupported("section requires parallel Y cylinders and circular caps".into());
        let mut corners = Vec::new();
        for (i, face) in self.faces().iter().enumerate() {
            match face.surface {
                Surface::Cylinder(c) if c.axis.x == 0. && c.axis.z == 0. => continue,
                Surface::Plane(p) if p.normal.x == 0. && p.normal.z == 0. => (),
                _ => return Err(unsupported()),
            }
            for l in self.face_loops(i as Ix) {
                let mut arcs = self.loop_half_edges(l).map(|h| {
                    let edge = self.half_edges()[h as usize].edge;
                    self.edge_arc(&self.edges()[edge as usize]).ok_or_else(unsupported)
                });
                let rim = arcs.next().ok_or_else(ambiguous)??;
                let c = rim.center;
                let mut r = rim.radius;
                for arc in arcs {
                    let arc = arc?;
                    if arc.center != c {
                        return Err(unsupported());
                    }
                    r = r.max(arc.radius);
                }
                // At y=1 the segment midpoint has x=hi-lo. Compare against
                // the radius before rounding the subtraction (even near tangency).
                let (lo, hi) = (offset.min(c.z), offset.max(c.z));
                match orient2d(Vec2::new(-2. * lo, 0.), Vec2::new(2. * hi, 2.), Vec2::new(r, 1.)) {
                    Sign::Positive => continue,
                    Sign::Zero => return Err(ambiguous()),
                    Sign::Negative => (),
                }
                let d = hi - lo;
                let dx = if d == 0. { r } else { libm::sqrt((r - d) * (r + d)) };
                if !dx.is_finite() || dx <= 0. {
                    return Err(ambiguous());
                }
                if !(c.x - dx).is_finite() || !(c.x + dx).is_finite() || !c.y.is_finite() {
                    return Err(ambiguous());
                }
                corners.extend([Vec2::new(c.x - dx, c.y), Vec2::new(c.x + dx, c.y)]);
            }
        }
        rings(corners)
    }
}

// Each horizontal cap and vertical wall alternates between material and
// air. Pair consecutive crossings on each line, then walk alternating edges.
fn rings(points: Vec<Vec2>) -> Result<Vec<Vec<Vec2>>, BrepError> {
    let mut links = vec![[0; 2]; points.len()];
    let mut order: Vec<_> = (0..points.len()).collect();
    for axis in [0, 1] {
        let key = |i: usize| {
            let p = points[i];
            if axis == 0 { [p.x, p.y] } else { [p.y, p.x] }
        };
        order.sort_unstable_by(|&a, &b| key(a).partial_cmp(&key(b)).unwrap_or(std::cmp::Ordering::Equal));
        if axis == 0 && order.windows(2).any(|w| points[w[0]] == points[w[1]]) {
            return Err(ambiguous());
        }
        for &[a, b] in order.as_chunks::<2>().0 {
            if key(a)[0] != key(b)[0] {
                return Err(ambiguous());
            }
            links[a][axis] = b;
            links[b][axis] = a;
        }
    }
    let mut seen = vec![false; points.len()];
    let mut out = Vec::new();
    for start in order {
        if seen[start] {
            continue;
        }
        let mut ring = Vec::new();
        let mut i = start;
        loop {
            seen[i] = true;
            ring.push(points[i]);
            i = links[i][ring.len() % 2];
            if i == start {
                break;
            }
        }
        out.push(ring);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn ring_order_is_independent_of_cap_order(w in 1..1000u32,h in 1..1000u32, keys in any::<[u32;4]>()) {
            let (w,h) = (f64::from(w), f64::from(h));
            let rectangle = [Vec2::new(0.,0.),Vec2::new(w,0.),Vec2::new(w,h),Vec2::new(0.,h)];
            let mut indices = [0,1,2,3];
            indices.sort_by_key(|&i| keys[i]);
            prop_assert_eq!(rings(indices.map(|i| rectangle[i]).to_vec()).unwrap(),vec![rectangle]);
        }
    }

    #[test]
    fn touching_corners_are_ambiguous() {
        let p = Vec2::new;
        let points = vec![p(0., 0.), p(1., 0.), p(1., 1.), p(0., 1.), p(1., 1.), p(2., 1.), p(2., 2.), p(1., 2.)];
        assert!(matches!(rings(points), Err(BrepError::Degenerate(_))));
    }
}
