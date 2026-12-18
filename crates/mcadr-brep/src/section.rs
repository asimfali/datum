//! Analytical sections of stepped parts with parallel cylindrical walls.
use std::cmp::Ordering;

use crate::orthographic::clipped_projection;
use crate::tess::{segments_touch, triangulate_loops};
use crate::{Body, BrepError, Ix, OrthographicProjection, Surface};
use mcadr_math::{Sign, Vec2, Vec3, orient2d};

fn degenerate(message: &str) -> BrepError {
    BrepError::Degenerate(message.into())
}

fn ambiguous() -> BrepError {
    degenerate("ambiguous or tangent cylindrical section")
}

/// A connected material region of a cutting plane bounded by an outer ring and its holes.
/// Rings are canonical: counterclockwise outer, clockwise holes, each starting at its
/// lexicographically smallest vertex.
#[derive(Clone, Debug, PartialEq)]
pub struct SectionRegion {
    pub outer: Vec<Vec2>,
    pub holes: Vec<Vec<Vec2>>,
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

fn validate_section_plane(frame: [Vec3; 3], plane_z: f64) -> Result<f64, BrepError> {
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
    Ok(plane_z * eye.z)
}

/// Visible lines behind the cutting plane plus a cap from already classified material regions in
/// the view frame's model coordinates. `frame` is [right, up, towards the viewer] for a Top or
/// Bottom view of a z-constant plane.
pub fn section_projection_regions(
    body: &Body,
    frame: [Vec3; 3],
    plane_z: f64,
    regions: &[SectionRegion],
) -> Result<OrthographicProjection, BrepError> {
    let depth = validate_section_plane(frame, plane_z)?;
    let cap: Vec<[Vec3; 3]> = triangulate_regions(regions)?.into_iter().map(|tri| tri.map(|p| Vec3::new(p.x, p.y, depth))).collect();
    clipped_projection(body, frame, depth, &cap)
}

/// Visible lines of the part of `body` behind the cutting plane at z = `plane_z`, plus the
/// section cap as an occluder. `frame` is [right, up, towards the viewer] for a Top or Bottom
/// view of a z-constant plane. `contours` are the closed material rings in model XY from
/// [`Body::cylindrical_section_xy`], projected into the view frame for the cap.
pub fn section_projection(body: &Body, frame: [Vec3; 3], plane_z: f64, contours: &[Vec<Vec2>]) -> Result<OrthographicProjection, BrepError> {
    validate_section_plane(frame, plane_z)?;
    let [right, up, _] = frame;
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
    let regions = classify_section_regions(&rings)?;
    section_projection_regions(body, frame, plane_z, &regions)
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

fn point_cmp(a: Vec2, b: Vec2) -> Ordering {
    a.x.total_cmp(&b.x).then_with(|| a.y.total_cmp(&b.y))
}

fn ring_cmp(a: &[Vec2], b: &[Vec2]) -> Ordering {
    for (pa, pb) in a.iter().zip(b) {
        let order = point_cmp(*pa, *pb);
        if order != Ordering::Equal {
            return order;
        }
    }
    a.len().cmp(&b.len())
}

fn min_vertex(ring: &[Vec2]) -> usize {
    ring.iter().enumerate().skip(1).fold(0, |best, (index, point)| if point_cmp(*point, ring[best]) == Ordering::Less { index } else { best })
}

fn ring_orientation(ring: &[Vec2]) -> Result<Sign, BrepError> {
    let n = ring.len();
    let start = min_vertex(ring);
    match orient2d(ring[(start + n - 1) % n], ring[start], ring[(start + 1) % n]) {
        Sign::Zero => Err(degenerate("section ring has zero area or collinear orientation")),
        orientation => Ok(orientation),
    }
}

fn canonical_ring(ring: &[Vec2], orientation: Sign, counterclockwise: bool) -> Vec<Vec2> {
    let mut points: Vec<Vec2> =
        if (orientation == Sign::Positive) == counterclockwise { ring.to_vec() } else { ring.iter().rev().copied().collect() };
    let start = min_vertex(&points);
    points.rotate_left(start);
    points
}

fn validate_ring(ring: &[Vec2]) -> Result<(), BrepError> {
    if ring.len() < 3 {
        return Err(degenerate("section ring has fewer than three vertices"));
    }
    if ring.iter().any(|p| !p.x.is_finite() || !p.y.is_finite()) {
        return Err(degenerate("section ring has non-finite coordinates"));
    }
    for k in 0..ring.len() {
        let (a, b) = (ring[k], ring[(k + 1) % ring.len()]);
        if a.x == b.x && a.y == b.y {
            return Err(degenerate("section ring has a zero-length edge"));
        }
    }
    let area = signed_area(ring);
    if !area.is_finite() {
        return Err(degenerate("section ring has non-finite area"));
    }
    Ok(())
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

/// Split simple closed rings into material regions by nesting parity: even depth is the
/// counterclockwise outer boundary of a region and the next odd level its clockwise holes.
/// Deeper even levels are separate material islands. Rings must not touch or cross each other
/// or themselves. Output order and each ring's traversal are canonical.
pub fn classify_section_regions(rings: &[Vec<Vec2>]) -> Result<Vec<SectionRegion>, BrepError> {
    if rings.is_empty() {
        return Err(degenerate("section regions require at least one ring"));
    }
    for ring in rings {
        validate_ring(ring)?;
    }
    let orientations: Vec<Sign> = rings.iter().map(|ring| ring_orientation(ring)).collect::<Result<_, _>>()?;
    if rings_touch(rings) {
        return Err(degenerate("section contour rings touch or cross"));
    }
    let n = rings.len();
    let depths: Vec<usize> = (0..n).map(|i| (0..n).filter(|&j| j != i && winding(&rings[j], rings[i][0]) != 0).count()).collect();
    let mut regions = Vec::new();
    for i in 0..n {
        if !depths[i].is_multiple_of(2) {
            continue;
        }
        let outer = canonical_ring(&rings[i], orientations[i], true);
        let mut holes: Vec<Vec<Vec2>> = (0..n)
            .filter(|&j| depths[j] == depths[i] + 1 && winding(&rings[i], rings[j][0]) != 0)
            .map(|j| canonical_ring(&rings[j], orientations[j], false))
            .collect();
        holes.sort_by(|a, b| ring_cmp(a, b));
        regions.push(SectionRegion { outer, holes });
    }
    regions.sort_by(region_cmp);
    Ok(regions)
}

fn region_cmp(a: &SectionRegion, b: &SectionRegion) -> Ordering {
    ring_cmp(&a.outer, &b.outer).then_with(|| {
        for (ha, hb) in a.holes.iter().zip(&b.holes) {
            let order = ring_cmp(ha, hb);
            if order != Ordering::Equal {
                return order;
            }
        }
        a.holes.len().cmp(&b.holes.len())
    })
}

fn triangulate_regions(regions: &[SectionRegion]) -> Result<Vec<[Vec2; 3]>, BrepError> {
    let cap_error = || degenerate("section cap cannot be triangulated");
    let mut triangles = Vec::new();
    for region in regions {
        let mut loops = Vec::with_capacity(1 + region.holes.len());
        loops.push(region.outer.clone());
        loops.extend(region.holes.iter().cloned());
        triangles.extend(triangulate_loops(&loops).map_err(|()| cap_error())?);
    }
    if triangles.is_empty() {
        return Err(cap_error());
    }
    Ok(triangles)
}

// Classify rings into material regions, then triangulate each region as an outer loop with
// its holes.
#[cfg(test)]
fn cap_triangles(rings: &[Vec<Vec2>]) -> Result<Vec<[Vec2; 3]>, BrepError> {
    triangulate_regions(&classify_section_regions(rings)?)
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

    fn axis_rect(x0: f64, y0: f64, x1: f64, y1: f64) -> Vec<Vec2> {
        vec![Vec2::new(x0, y0), Vec2::new(x1, y0), Vec2::new(x1, y1), Vec2::new(x0, y1)]
    }

    fn canonical_cw_rect(x0: f64, y0: f64, x1: f64, y1: f64) -> Vec<Vec2> {
        vec![Vec2::new(x0, y0), Vec2::new(x0, y1), Vec2::new(x1, y1), Vec2::new(x1, y0)]
    }

    fn ring_variants(ring: &[Vec2]) -> Vec<Vec<Vec2>> {
        let mut variants = Vec::new();
        for reverse in [false, true] {
            let base: Vec<Vec2> = if reverse { ring.iter().rev().copied().collect() } else { ring.to_vec() };
            for shift in 0..base.len() {
                let mut points = base.clone();
                points.rotate_left(shift);
                variants.push(points);
            }
        }
        variants
    }

    #[test]
    fn classify_separates_outer_holes_and_nested_islands_in_canonical_order() {
        let outer = axis_rect(-4.0, -4.0, 4.0, 4.0);
        let left_hole = axis_rect(-2.5, -0.5, -1.5, 0.5);
        let right_hole = axis_rect(1.0, -0.5, 2.0, 0.5);
        let island = axis_rect(-2.2, -0.2, -1.8, 0.2);
        let island_hole = axis_rect(-2.1, -0.1, -1.9, 0.1);
        let separate = axis_rect(6.0, -1.0, 8.0, 1.0);
        let mut reversed_left = left_hole.clone();
        reversed_left.reverse();
        reversed_left.rotate_left(2);
        let mut rotated_outer = outer.clone();
        rotated_outer.rotate_left(1);
        let mut reversed_right = right_hole.clone();
        reversed_right.reverse();
        let mut rotated_separate = separate.clone();
        rotated_separate.rotate_left(3);

        let regions =
            classify_section_regions(&[rotated_separate, reversed_right, island_hole.clone(), rotated_outer, reversed_left, island.clone()]).unwrap();
        assert_eq!(
            regions,
            vec![
                SectionRegion {
                    outer: axis_rect(-4.0, -4.0, 4.0, 4.0),
                    holes: vec![canonical_cw_rect(-2.5, -0.5, -1.5, 0.5), canonical_cw_rect(1.0, -0.5, 2.0, 0.5),],
                },
                SectionRegion { outer: axis_rect(-2.2, -0.2, -1.8, 0.2), holes: vec![canonical_cw_rect(-2.1, -0.1, -1.9, 0.1)] },
                SectionRegion { outer: axis_rect(6.0, -1.0, 8.0, 1.0), holes: Vec::new() },
            ]
        );
        for region in &regions {
            assert!(signed_area(&region.outer) > 0.0, "outer must be counterclockwise: {:?}", region.outer);
            let mut points: Vec<Vec2> = region.outer.clone();
            for hole in &region.holes {
                assert!(signed_area(hole) < 0.0, "hole must be clockwise: {hole:?}");
                points.extend(hole.iter().copied());
            }
            for point in &points {
                assert!(point.x.is_finite() && point.y.is_finite());
            }
            for ring in std::iter::once(&region.outer).chain(region.holes.iter()) {
                let minimum = ring.iter().copied().min_by(|a, b| point_cmp(*a, *b)).unwrap();
                assert_eq!(ring[0], minimum, "ring starts at its lexicographically smallest vertex");
            }
        }
        assert_eq!(regions[0].holes.len(), 2);
        assert_eq!(regions[1].holes.len(), 1);
        assert!(regions[2].holes.is_empty());
    }

    #[test]
    fn exact_orientation_handles_thin_far_and_non_dyadic_collinear_rings() {
        let (x0, y0, w, h) = (1.0e8, 1.0e8, 1.0, 1.0e-4);
        let ccw = vec![Vec2::new(x0, y0), Vec2::new(x0 + w, y0), Vec2::new(x0 + w, y0 + h), Vec2::new(x0, y0 + h)];
        let cw: Vec<Vec2> = ccw.iter().rev().copied().collect();
        assert!(signed_area(&ccw) <= 0.0, "naive shoelace must lose the positive area: {}", signed_area(&ccw));
        assert!(signed_area(&cw) >= 0.0, "naive shoelace must lose the negative area: {}", signed_area(&cw));
        let expected = vec![SectionRegion { outer: ccw.clone(), holes: Vec::new() }];
        assert_eq!(classify_section_regions(&[ccw]).unwrap(), expected);
        assert_eq!(classify_section_regions(&[cw]).unwrap(), expected);

        let collinear = vec![Vec2::new(0.1, 0.7), Vec2::new(0.3, 0.7), Vec2::new(0.5, 0.7)];
        assert_ne!(signed_area(&collinear), 0.0, "naive shoelace rounds away from zero");
        assert!(matches!(classify_section_regions(&[collinear]), Err(BrepError::Degenerate(_))));
    }

    #[test]
    fn classify_is_independent_of_ring_order_orientation_and_start() {
        let rings =
            vec![axis_rect(-4.0, -4.0, 4.0, 4.0), axis_rect(-1.5, -0.5, -0.5, 0.5), axis_rect(-1.0, -0.2, -0.8, 0.2), axis_rect(6.0, -1.0, 8.0, 1.0)];
        let expected = classify_section_regions(&rings).unwrap();
        let mut orders = Vec::new();
        for a in 0..4 {
            for b in 0..4 {
                if b == a {
                    continue;
                }
                for c in 0..4 {
                    if c == a || c == b {
                        continue;
                    }
                    for d in 0..4 {
                        if d == a || d == b || d == c {
                            continue;
                        }
                        orders.push([a, b, c, d]);
                    }
                }
            }
        }
        assert_eq!(orders.len(), 24);
        for order in orders {
            let input: Vec<_> = order.into_iter().map(|index| rings[index].clone()).collect();
            assert_eq!(classify_section_regions(&input).unwrap(), expected, "order {order:?}");
        }
        let variants: Vec<_> = rings.iter().map(|ring| ring_variants(ring)).collect();
        let mut checked = 0;
        for a in &variants[0] {
            for b in &variants[1] {
                for c in &variants[2] {
                    for d in &variants[3] {
                        let input = vec![d.clone(), b.clone(), a.clone(), c.clone()];
                        assert_eq!(classify_section_regions(&input).unwrap(), expected);
                        checked += 1;
                    }
                }
            }
        }
        assert_eq!(checked, 8 * 8 * 8 * 8);
    }

    #[test]
    fn classify_rejects_invalid_and_touching_rings_with_clear_diagnostics() {
        let p = Vec2::new;
        let reject = |rings: &[Vec<Vec2>]| match classify_section_regions(rings) {
            Err(BrepError::Degenerate(message)) => {
                assert!(!message.is_empty());
                message
            }
            other => panic!("expected Degenerate, got {other:?}"),
        };
        assert!(reject(&[]).contains("ring"));
        for ring in [vec![], vec![p(0.0, 0.0)], vec![p(0.0, 0.0), p(1.0, 0.0)]] {
            assert!(reject(&[ring]).contains("three"));
        }
        for ring in [
            vec![p(f64::NAN, 0.0), p(1.0, 0.0), p(1.0, 1.0)],
            vec![p(0.0, f64::INFINITY), p(1.0, 0.0), p(1.0, 1.0)],
            vec![p(0.0, f64::NEG_INFINITY), p(1.0, 0.0), p(1.0, 1.0)],
        ] {
            assert!(reject(&[ring]).contains("finite"));
        }
        assert!(reject(&[vec![p(0.0, 0.0), p(1.0, 0.0), p(2.0, 0.0)]]).contains("area"));
        assert!(reject(&[vec![p(1e308, 1e308), p(1e308, -1e308), p(-1e308, 0.0)]]).contains("area"));
        assert!(reject(&[vec![p(0.0, 0.0), p(0.0, 0.0), p(1.0, 0.0), p(0.0, 1.0)]]).contains("zero-length"));
        assert!(reject(&[vec![p(0.0, 0.0), p(1.0, 0.0), p(1.0, 1.0), p(0.0, 0.0)]]).contains("zero-length"));

        let bowtie = vec![p(0.0, 0.0), p(1.0, 1.0), p(1.0, 0.0), p(0.0, 1.0)];
        assert!(reject(&[bowtie]).contains("touch"));
        let self_touch = vec![p(0.0, 0.0), p(2.0, 0.0), p(2.0, 2.0), p(1.0, 1.0), p(0.0, 2.0), p(1.0, 1.0)];
        assert!(reject(&[self_touch]).contains("touch"));
        let edge_touch = [axis_rect(0.0, 0.0, 2.0, 2.0), axis_rect(2.0, 0.0, 4.0, 2.0)];
        assert!(reject(&edge_touch).contains("touch"));
        let point_touch = [axis_rect(0.0, 0.0, 2.0, 2.0), axis_rect(2.0, 2.0, 4.0, 4.0)];
        assert!(reject(&point_touch).contains("touch"));
        let vertex_on_edge = [axis_rect(0.0, 0.0, 4.0, 4.0), axis_rect(2.0, 4.0, 4.0, 6.0)];
        assert!(reject(&vertex_on_edge).contains("touch"));
        let crossing = [axis_rect(0.0, 0.0, 3.0, 3.0), axis_rect(2.0, 2.0, 5.0, 5.0)];
        assert!(reject(&crossing).contains("touch"));
        let hole_touching_outer = [axis_rect(0.0, 0.0, 4.0, 4.0), axis_rect(1.0, 0.0, 2.0, 2.0)];
        assert!(reject(&hole_touching_outer).contains("touch"));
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
        let touching = [axis_rect(0.0, 0.0, 2.0, 2.0), axis_rect(2.0, 0.0, 4.0, 2.0)];
        assert!(matches!(section_projection(&body, crate::STANDARD_FRAMES[1], 5.0, &touching), Err(BrepError::Degenerate(_))));
    }
}
