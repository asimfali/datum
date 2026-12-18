//! Analytical sections of stepped parts with parallel cylindrical walls.
use crate::orthographic::clipped_projection;
use crate::tess::{segments_touch, triangulate_loops};
use crate::{Body, BrepError, Ix, OrthographicProjection, Surface};
use mcadr_math::{Sign, Vec2, Vec3, orient2d};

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

/// Visible lines of the part of `body` behind the cutting plane at z = `plane_z`, plus the
/// section cap as an occluder. `frame` is [right, up, towards the viewer] for a Top or Bottom
/// view of a z-constant plane. `contours` are the closed material rings in model XY from
/// [`Body::cylindrical_section_xy`], projected into the view frame for the cap.
pub fn section_projection(body: &Body, frame: [Vec3; 3], plane_z: f64, contours: &[Vec<Vec2>]) -> Result<OrthographicProjection, BrepError> {
    let [right, up, eye] = frame;
    let supported = plane_z.is_finite()
        && right.z == 0.0
        && up.z == 0.0
        && eye.x == 0.0
        && eye.y == 0.0
        && (eye.z == 1.0 || eye.z == -1.0)
        && right.dot(right) == 1.0
        && up.dot(up) == 1.0
        && right.dot(up) == 0.0
        && right.cross(up) == eye;
    if !supported {
        return Err(BrepError::Unsupported("section projection requires a z-constant plane and a top or bottom frame".into()));
    }
    let rings: Vec<Vec<Vec2>> = contours
        .iter()
        .map(|ring| {
            ring.iter()
                .map(|&p| {
                    let world = Vec3::new(p.x, p.y, plane_z);
                    Vec2::new(world.dot(right), world.dot(up))
                })
                .collect()
        })
        .collect();
    let depth = plane_z * eye.z;
    let cap: Vec<[Vec3; 3]> = cap_triangles(&rings)?.into_iter().map(|tri| tri.map(|p| Vec3::new(p.x, p.y, depth))).collect();
    clipped_projection(body, frame, depth, &cap)
}

fn signed_area(ring: &[Vec2]) -> f64 {
    let n = ring.len();
    (0..n)
        .map(|k| {
            let (a, b) = (ring[k], ring[(k + 1) % n]);
            a.x * b.y - b.x * a.y
        })
        .sum::<f64>()
        * 0.5
}

fn winding(ring: &[Vec2], p: Vec2) -> i32 {
    let mut winding = 0i32;
    for k in 0..ring.len() {
        let (a, b) = (ring[k], ring[(k + 1) % ring.len()]);
        if a.y <= p.y && b.y > p.y && orient2d(a, b, p) == Sign::Positive {
            winding += 1;
        } else if a.y > p.y && b.y <= p.y && orient2d(a, b, p) == Sign::Negative {
            winding -= 1;
        }
    }
    winding
}

fn oriented(ring: &[Vec2], counterclockwise: bool) -> Vec<Vec2> {
    if (signed_area(ring) > 0.0) == counterclockwise { ring.to_vec() } else { ring.iter().rev().copied().collect() }
}

fn rings_touch(rings: &[Vec<Vec2>]) -> bool {
    for (i, ring) in rings.iter().enumerate() {
        let n = ring.len();
        for k in 0..n {
            let (a, b) = (ring[k], ring[(k + 1) % n]);
            for m in (k + 2)..n {
                if k == 0 && m == n - 1 {
                    continue;
                }
                if segments_touch(a, b, ring[m], ring[(m + 1) % n]) {
                    return true;
                }
            }
            for other in &rings[i + 1..] {
                for m in 0..other.len() {
                    if segments_touch(a, b, other[m], other[(m + 1) % other.len()]) {
                        return true;
                    }
                }
            }
        }
    }
    false
}

// Split the rings by nesting parity: even depth is material, the next odd level its holes.
// Exact winding numbers decide containment; multiple material islands become separate caps.
fn cap_triangles(rings: &[Vec<Vec2>]) -> Result<Vec<[Vec2; 3]>, BrepError> {
    let degenerate = || BrepError::Degenerate("section cap cannot be triangulated".into());
    if rings.is_empty() || rings.iter().any(|ring| ring.len() < 3) {
        return Err(degenerate());
    }
    for ring in rings {
        let area = signed_area(ring);
        if !area.is_finite() || area == 0.0 {
            return Err(degenerate());
        }
    }
    if rings_touch(rings) {
        return Err(BrepError::Degenerate("section contour rings touch or cross".into()));
    }
    let n = rings.len();
    let depths: Vec<usize> = (0..n).map(|i| (0..n).filter(|&j| j != i && winding(&rings[j], rings[i][0]) != 0).count()).collect();
    let mut triangles = Vec::new();
    for i in 0..n {
        if !depths[i].is_multiple_of(2) {
            continue;
        }
        let mut loops = vec![oriented(&rings[i], true)];
        for j in 0..n {
            if depths[j] == depths[i] + 1 && winding(&rings[i], rings[j][0]) != 0 {
                loops.push(oriented(&rings[j], false));
            }
        }
        triangles.extend(triangulate_loops(&loops).map_err(|()| degenerate())?);
    }
    if triangles.is_empty() {
        return Err(degenerate());
    }
    Ok(triangles)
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
    use crate::TopoId;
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

    fn covered(triangles: &[[Vec2; 3]], p: Vec2) -> bool {
        triangles.iter().any(|tri| (0..3).all(|k| orient2d(tri[k], tri[(k + 1) % 3], p) != Sign::Negative))
    }

    #[test]
    fn cap_fills_material_regions_with_holes_by_nesting_parity() {
        let rect = |x0: f64, y0: f64, x1: f64, y1: f64| vec![Vec2::new(x0, y0), Vec2::new(x1, y0), Vec2::new(x1, y1), Vec2::new(x0, y1)];
        // Outer, separate island and inner island given clockwise, hole counterclockwise:
        // orientation must not matter, and material alternates with nesting depth.
        let outer = rect(-4.0, -4.0, 4.0, 4.0).into_iter().rev().collect();
        let hole = rect(-1.0, -1.0, 1.0, 1.0);
        let island = rect(6.0, -1.0, 8.0, 1.0).into_iter().rev().collect();
        let inner_island = rect(-0.5, -0.5, 0.5, 0.5).into_iter().rev().collect();
        let triangles = cap_triangles(&[outer, hole, island, inner_island]).unwrap();
        for tri in &triangles {
            assert_eq!(orient2d(tri[0], tri[1], tri[2]), Sign::Positive);
        }
        let area: f64 = triangles.iter().map(|[a, b, c]| 0.5 * ((b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x))).sum();
        assert_eq!(area, 65.0, "8x8 outer minus 2x2 hole plus 2x2 island plus 1x1 inner island");
        assert!(covered(&triangles, Vec2::new(-3.0, 0.0)));
        assert!(!covered(&triangles, Vec2::new(0.75, 0.75)), "the hole stays open around its inner island");
        assert!(covered(&triangles, Vec2::new(0.0, 0.0)), "depth-2 island is material");
        assert!(covered(&triangles, Vec2::new(7.0, 0.0)), "the separate island is filled");
        assert!(!covered(&triangles, Vec2::new(5.0, 0.0)), "space between components stays open");
    }

    #[test]
    fn cap_rejects_touching_and_self_intersecting_rings() {
        let rect = |x0: f64, y0: f64, x1: f64, y1: f64| vec![Vec2::new(x0, y0), Vec2::new(x1, y0), Vec2::new(x1, y1), Vec2::new(x0, y1)];
        let touching = [rect(0.0, 0.0, 2.0, 2.0), rect(2.0, 0.0, 4.0, 2.0)];
        assert!(matches!(cap_triangles(&touching), Err(BrepError::Degenerate(_))));
        let bowtie = vec![Vec2::new(0., 0.), Vec2::new(1., 1.), Vec2::new(1., 0.), Vec2::new(0., 1.)];
        assert!(matches!(cap_triangles(&[bowtie]), Err(BrepError::Degenerate(_))));
    }

    #[test]
    fn section_projection_validates_frame_and_reports_cap_errors() {
        let body = crate::cuboid(TopoId::derive("box").finish(), Vec3::ZERO, Vec3::new(10., 20., 10.)).unwrap();
        let ring = vec![Vec2::new(0., 0.), Vec2::new(10., 0.), Vec2::new(10., 20.), Vec2::new(0., 20.)];
        let projection = section_projection(&body, crate::STANDARD_FRAMES[1], 5.0, std::slice::from_ref(&ring)).unwrap();
        assert!(projection.lines.len() <= 4);
        assert!(matches!(section_projection(&body, crate::STANDARD_FRAMES[0], 5.0, std::slice::from_ref(&ring)), Err(BrepError::Unsupported(_))));
        assert!(matches!(
            section_projection(&body, crate::STANDARD_FRAMES[1], f64::NAN, std::slice::from_ref(&ring)),
            Err(BrepError::Unsupported(_))
        ));
        let bowtie = vec![Vec2::new(0., 0.), Vec2::new(1., 1.), Vec2::new(1., 0.), Vec2::new(0., 1.)];
        assert!(matches!(section_projection(&body, crate::STANDARD_FRAMES[1], 5.0, &[bowtie]), Err(BrepError::Degenerate(_))));
    }
}
