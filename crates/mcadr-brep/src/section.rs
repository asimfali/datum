//! Analytical sections of stepped parts with parallel cylindrical walls.
use std::cmp::Ordering;
use std::collections::BTreeMap;

use crate::orthographic::clipped_projection;
use crate::tess::{segments_touch, triangulate_loops};
use crate::{Body, BrepError, Ix, OrthographicProjection, Surface, TopoId};
use mcadr_math::{Rigid, Sign, Vec2, Vec3, orient2d};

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

/// Provenance for a Y-axis cylinder intersected by a z-constant cutting plane.
#[derive(Clone, Debug, PartialEq)]
pub struct SectionCylinder {
    pub id: TopoId,
    pub face_ids: Vec<TopoId>,
    pub rim_circle_ids: Vec<TopoId>,
    pub internal: bool,
    pub through_axis: bool,
    pub axis_origin: Vec3,
    pub axis_dir: Vec3,
    pub radius: f64,
    pub cut_half_width: f64,
    pub y_span: [f64; 2],
}

/// Closed cut-plane rings and the cylindrical walls that produced them.
#[derive(Clone, Debug, PartialEq)]
pub struct CylindricalSection {
    pub rings: Vec<Vec<Vec2>>,
    pub cylinders: Vec<SectionCylinder>,
}

fn coordinate_key(value: f64) -> u64 {
    if value == 0.0 { 0 } else { value.to_bits() }
}

fn vector_key(v: Vec3) -> [u64; 3] {
    v.to_array().map(coordinate_key)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct PlaneKey {
    normal: [u64; 3],
    offset: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct CylinderKey {
    axis: [u64; 3],
    origin: [u64; 3],
    convex: bool,
}

#[derive(Clone, Copy, Debug)]
struct Bounds {
    min: Vec3,
    max: Vec3,
}

impl Bounds {
    fn new((min, max): (Vec3, Vec3)) -> Self {
        Self { min, max }
    }

    fn union(self, other: Self) -> Self {
        Self {
            min: Vec3::new(self.min.x.min(other.min.x), self.min.y.min(other.min.y), self.min.z.min(other.min.z)),
            max: Vec3::new(self.max.x.max(other.max.x), self.max.y.max(other.max.y), self.max.z.max(other.max.z)),
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum SymmetrySurface {
    Plane { key: PlaneKey },
    Cylinder { key: CylinderKey, radius: f64 },
}

/// Exact surface key of a face for symmetry tests of the section class (planes and axis-aligned
/// cylinders). Unsupported surfaces return `None`, which makes the body count as asymmetric.
fn symmetry_surface(surface: &Surface) -> Option<SymmetrySurface> {
    match surface {
        Surface::Plane(plane) => {
            let normal = plane.normal;
            let offset = normal.dot(plane.origin);
            if !normal.to_array().into_iter().chain([offset]).all(f64::is_finite) {
                return None;
            }
            Some(SymmetrySurface::Plane { key: PlaneKey { normal: vector_key(normal), offset: coordinate_key(offset) } })
        }
        Surface::Cylinder(cylinder) => {
            let mut axis = cylinder.axis;
            if !axis.to_array().into_iter().chain(cylinder.origin.to_array()).chain([cylinder.radius]).all(f64::is_finite)
                || !cylinder.radius.is_finite()
                || cylinder.radius <= 0.0
            {
                return None;
            }
            let components = axis.to_array();
            let first = components.iter().position(|&value| value != 0.0)?;
            if components[first] < 0.0 {
                axis = Vec3::new(-axis.x, -axis.y, -axis.z);
            }
            let components = axis.to_array();
            let mut axes = components.iter().enumerate().filter(|(_, value)| **value != 0.0);
            let (along, component) = axes.next()?;
            if axes.next().is_some() || component.abs() != 1.0 {
                return None;
            }
            // A cylinder's origin may sit anywhere on its axis line; zero the along-axis coordinate.
            let mut origin = cylinder.origin.to_array();
            origin[along] = 0.0;
            let key = CylinderKey { axis: vector_key(axis), origin: origin.map(coordinate_key), convex: cylinder.convex };
            Some(SymmetrySurface::Cylinder { key, radius: cylinder.radius })
        }
        Surface::Cone(_) | Surface::Torus(_) | Surface::CubicWall(_) | Surface::Bicubic(_) | Surface::Wall(_) => None,
    }
}

// D229: the kernel's accepted rounding bound for derived coordinates, `64 * EPSILON * scale`.
// Derived cylinder radii and face boundary boxes compare through this existing rule instead of
// introducing a new tolerance.
fn within_core_rounding(value: f64, scale: f64) -> bool {
    value.abs() <= 64.0 * f64::EPSILON * scale
}

fn bounds_match(a: Bounds, b: Bounds) -> bool {
    let close = |a: f64, b: f64| within_core_rounding(a - b, a.abs().max(b.abs()));
    [a.min.x, a.min.y, a.min.z, a.max.x, a.max.y, a.max.z]
        .into_iter()
        .zip([b.min.x, b.min.y, b.min.z, b.max.x, b.max.y, b.max.z])
        .all(|(a, b)| close(a, b))
}

#[derive(Clone, Copy, Debug)]
struct CylinderGroup {
    radius: f64,
    bounds: Bounds,
}

fn collapse_cylinders(mut faces: Vec<(f64, Bounds)>) -> Vec<CylinderGroup> {
    faces.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut out: Vec<CylinderGroup> = Vec::new();
    for (radius, bounds) in faces {
        if let Some(last) = out.last_mut()
            && within_core_rounding(radius - last.radius, radius.abs().max(last.radius.abs()))
        {
            last.bounds = last.bounds.union(bounds);
            continue;
        }
        out.push(CylinderGroup { radius, bounds });
    }
    out
}

fn cylinder_groups_match(a: &[CylinderGroup], b: &[CylinderGroup]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .all(|(a, b)| within_core_rounding(a.radius - b.radius, a.radius.abs().max(b.radius.abs())) && bounds_match(a.bounds, b.bounds))
}

struct SymmetrySurfaces {
    planes: BTreeMap<PlaneKey, Bounds>,
    cylinders: BTreeMap<CylinderKey, Vec<CylinderGroup>>,
}

fn symmetry_surfaces_match(original: &SymmetrySurfaces, mirror: &SymmetrySurfaces) -> bool {
    original.planes.len() == mirror.planes.len()
        && original
            .planes
            .iter()
            .zip(&mirror.planes)
            .all(|((a_key, a_bounds), (b_key, b_bounds))| a_key == b_key && bounds_match(*a_bounds, *b_bounds))
        && original.cylinders.len() == mirror.cylinders.len()
        && original
            .cylinders
            .iter()
            .zip(&mirror.cylinders)
            .all(|((a_key, a_groups), (b_key, b_groups))| a_key == b_key && cylinder_groups_match(a_groups, b_groups))
}

fn symmetry_surfaces(body: &Body) -> Option<SymmetrySurfaces> {
    let mut planes: BTreeMap<PlaneKey, Bounds> = BTreeMap::new();
    let mut cylinders: BTreeMap<CylinderKey, Vec<(f64, Bounds)>> = BTreeMap::new();
    for (f, face) in body.faces().iter().enumerate() {
        let key = symmetry_surface(&face.surface)?;
        let bounds = Bounds::new(body.face_bounds(f as Ix, &Rigid::IDENTITY));
        match key {
            // Coplanar face splits may differ after boolean cuts; a plane is its locus, while its
            // union face bounds keep a blind hole bottom from matching a through-hole opening.
            SymmetrySurface::Plane { key } => {
                let entry = planes.entry(key).or_insert(bounds);
                *entry = entry.union(bounds);
            }
            // Coaxial cylinder faces split differently on opposite sides after boolean cuts; radii
            // and union bounds of the whole cylinder must mirror.
            SymmetrySurface::Cylinder { key, radius } => cylinders.entry(key).or_default().push((radius, bounds)),
        }
    }
    let cylinders = cylinders.into_iter().map(|(key, faces)| (key, collapse_cylinders(faces))).collect();
    Some(SymmetrySurfaces { planes, cylinders })
}

impl Body {
    /// Whether reflection in the horizontal plane `z = plane_z` leaves the body symmetric.
    /// Plane and cylinder-axis coordinates compare through normalized bit keys; coplanar and
    /// coaxial face splits are grouped by exact surface key and compared by their union face
    /// bounds and by derived cylinder radii using the kernel's existing D229 rounding bound.
    /// Only the section class (planes and axis-aligned cylinders) is supported; other surfaces
    /// return `false` so that the section mark stays visible.
    pub fn symmetric_about_z(&self, plane_z: f64) -> bool {
        if !plane_z.is_finite() {
            return false;
        }
        let Ok(reflected) = self.reflected(Vec3::new(0.0, 0.0, plane_z), Vec3::new(0.0, 0.0, 1.0)) else {
            return false;
        };
        let (Some(original), Some(mirror)) = (symmetry_surfaces(self), symmetry_surfaces(&reflected)) else {
            return false;
        };
        symmetry_surfaces_match(&original, &mirror)
    }

    /// Intersect with z = offset, returning implicit closed rings in model XY.
    /// Supports Y-axis cylinders bounded by circular rims on transverse caps.
    /// An empty result means the plane missed the part.
    pub fn cylindrical_section_xy(&self, offset: f64) -> Result<Vec<Vec<Vec2>>, BrepError> {
        self.cylindrical_section_xy_detailed(offset).map(|section| section.rings)
    }

    /// Intersect with z = offset, returning both closed rings and traceable cylinder metadata.
    pub fn cylindrical_section_xy_detailed(&self, offset: f64) -> Result<CylindricalSection, BrepError> {
        if !offset.is_finite() {
            return Err(ambiguous());
        }
        let unsupported = || BrepError::Unsupported("section requires parallel Y cylinders and circular caps".into());
        let mut corners = Vec::new();
        let mut grouped: BTreeMap<Vec<TopoId>, SectionCylinder> = BTreeMap::new();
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

                let mut loop_edge_ids = Vec::new();
                let mut wall_face_ids = Vec::new();
                let mut internal = true;
                let mut all_cylinders = true;
                for h in self.loop_half_edges(l) {
                    let half = &self.half_edges()[h as usize];
                    loop_edge_ids.push(self.edges()[half.edge as usize].id);
                    let twin = &self.half_edges()[half.twin as usize];
                    let wall = &self.faces()[self.loops()[twin.loop_ix as usize].face as usize];
                    match wall.surface {
                        Surface::Cylinder(cyl) => {
                            wall_face_ids.push(wall.id);
                            internal &= !cyl.convex;
                        }
                        _ => all_cylinders = false,
                    }
                }
                if !all_cylinders || wall_face_ids.is_empty() {
                    continue;
                }
                wall_face_ids.sort_unstable();
                wall_face_ids.dedup();
                loop_edge_ids.sort_unstable();
                let rim_circle_id = loop_edge_ids.into_iter().fold(TopoId::derive("drawing.circle"), |key, id| key.id(id)).finish();
                let through_axis = d <= r * 1e-9;
                if let Some(existing) = grouped.get_mut(&wall_face_ids) {
                    existing.y_span[0] = existing.y_span[0].min(c.y);
                    existing.y_span[1] = existing.y_span[1].max(c.y);
                    existing.radius = existing.radius.max(r);
                    existing.cut_half_width = existing.cut_half_width.max(dx);
                    existing.internal &= internal;
                    existing.through_axis &= through_axis;
                    if !existing.rim_circle_ids.contains(&rim_circle_id) {
                        existing.rim_circle_ids.push(rim_circle_id);
                        existing.rim_circle_ids.sort_unstable();
                    }
                } else {
                    let id = wall_face_ids.iter().fold(TopoId::derive("drawing.section.cylinder"), |key, &id| key.id(id)).finish();
                    grouped.insert(
                        wall_face_ids.clone(),
                        SectionCylinder {
                            id,
                            face_ids: wall_face_ids,
                            rim_circle_ids: vec![rim_circle_id],
                            internal,
                            through_axis,
                            axis_origin: Vec3::new(c.x, 0.0, c.z),
                            axis_dir: Vec3::new(0.0, 1.0, 0.0),
                            radius: r,
                            cut_half_width: dx,
                            y_span: [c.y, c.y],
                        },
                    );
                }
            }
        }
        let rings = rings(corners)?;
        let cylinders = grouped.into_values().collect();
        Ok(CylindricalSection { rings, cylinders })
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
    fn symmetry_check_is_exact_for_cubes_prisms_and_unsupported_bodies() {
        let feature = TopoId::derive("cube").finish();
        let cube = crate::cuboid(feature, Vec3::new(-1.0, -1.0, -1.0), Vec3::new(1.0, 1.0, 1.0)).unwrap();
        let hash = cube.hash();
        assert!(cube.symmetric_about_z(0.0));
        assert!(!cube.symmetric_about_z(1.0));
        let reflected = cube.reflected(Vec3::ZERO, Vec3::new(0.0, 0.0, 1.0)).unwrap();
        assert_eq!(reflected.hash(), cube.reflected(Vec3::ZERO, Vec3::new(0.0, 0.0, 1.0)).unwrap().hash());
        assert_eq!(cube.hash(), hash, "reflection and symmetry checks must not change the body hash");

        let prism = crate::prism(feature, &[Vec2::new(0.0, 0.0), Vec2::new(4.0, 0.0), Vec2::new(2.0, 3.0)], 0.0, 2.0).unwrap();
        assert!(prism.symmetric_about_z(1.0));
        assert!(!prism.symmetric_about_z(0.0), "the cutting plane is not the prism's symmetry plane");

        // Flange profile from drawing-flange.json, turned about the Y axis: symmetric about z=0.
        let at = crate::Axis { origin: Vec3::ZERO, axis: Vec3::new(0.0, 1.0, 0.0), start: Vec3::new(1.0, 0.0, 0.0) };
        let flange_profile = |points: &[Vec2]| crate::ProfileLoop {
            points: points.to_vec(),
            vertices: (0..points.len())
                .map(|i| {
                    let id = TopoId::derive("flange.v").index(i as u64).finish();
                    [id, id]
                })
                .collect(),
            sides: (0..points.len()).map(|i| TopoId::derive("flange.side").index(i as u64).finish()).collect(),
            arcs: vec![None; points.len()],
        };
        let points =
            [Vec2::new(0.0, 5.0), Vec2::new(35.0, 5.0), Vec2::new(35.0, 12.5), Vec2::new(15.0, 12.5), Vec2::new(15.0, 35.0), Vec2::new(0.0, 35.0)];
        let flange = crate::revolve(
            &crate::Region {
                outer: flange_profile(&points),
                holes: Vec::new(),
                caps: [TopoId::derive("flange.c0").finish(), TopoId::derive("flange.c1").finish()],
            },
            &at,
            std::f64::consts::TAU,
        )
        .unwrap();
        let flange_hash = flange.hash();
        assert!(flange.symmetric_about_z(0.0));
        assert!(!flange.symmetric_about_z(3.0));
        assert_eq!(flange.hash(), flange_hash);

        // A cone is outside the supported section class and must count as asymmetric.
        let profile = crate::ProfileLoop {
            points: vec![Vec2::new(0.0, 0.0), Vec2::new(0.0, 5.0), Vec2::new(10.0, 2.0), Vec2::new(10.0, 0.0)],
            vertices: (0..4)
                .map(|i| {
                    let id = TopoId::derive("p").index(i as u64).finish();
                    [id, id]
                })
                .collect(),
            sides: (0..4).map(|i| TopoId::derive("side").index(i as u64).finish()).collect(),
            arcs: vec![None; 4],
        };
        let frustum = crate::revolve(
            &crate::Region { outer: profile, holes: Vec::new(), caps: [TopoId::derive("c0").finish(), TopoId::derive("c1").finish()] },
            &at,
            std::f64::consts::TAU,
        );
        if let Ok(frustum) = frustum {
            assert!(!frustum.symmetric_about_z(5.0), "cone surfaces are unsupported and must report false");
        }
    }

    #[test]
    fn symmetry_rejects_mismatched_mirrored_cylinder_radii_and_bounds() {
        let at = |x: f64, z: f64, radius: f64| {
            let surface = Surface::Cylinder(crate::Cylinder { origin: Vec3::new(x, 0.0, z), axis: Vec3::new(0.0, 1.0, 0.0), radius, convex: false });
            match symmetry_surface(&surface).unwrap() {
                SymmetrySurface::Cylinder { key, radius } => (key, radius),
                SymmetrySurface::Plane { .. } => panic!("expected a cylinder key"),
            }
        };
        let (positive, radius_a) = at(1.0, 3.0, 5.0);
        let (negative, radius_b) = at(1.0, -3.0, 5.1);
        assert_eq!(radius_a, 5.0);
        assert_eq!(radius_b, 5.1);
        assert_ne!(positive, negative);
        let bounds = |top: f64| Bounds { min: Vec3::new(0.0, 0.0, -1.0), max: Vec3::new(10.0, top, 1.0) };
        let make = |first: f64, second: f64, first_bounds: Bounds, second_bounds: Bounds| SymmetrySurfaces {
            planes: BTreeMap::new(),
            cylinders: BTreeMap::from([
                (positive, collapse_cylinders(vec![(first, first_bounds)])),
                (negative, collapse_cylinders(vec![(second, second_bounds)])),
            ]),
        };
        // Mirror swaps the radii between the two cylinder axes: different radii must be rejected.
        assert!(!symmetry_surfaces_match(&make(5.0, 5.1, bounds(5.0), bounds(5.0)), &make(5.1, 5.0, bounds(5.0), bounds(5.0))));
        // The D229 rounding bound accepts only derived ulp noise of the same radius.
        assert!(symmetry_surfaces_match(&make(5.0, 5.1, bounds(5.0), bounds(5.0)), &make(5.0 + 1e-15, 5.1 - 1e-15, bounds(5.0), bounds(5.0))));
        assert!(!symmetry_surfaces_match(&make(5.0, 5.0, bounds(5.0), bounds(5.0)), &make(5.0, 5.000_001, bounds(5.0), bounds(5.0))));
        // Same key and radius, but a different face extent along the axis is not symmetric.
        assert!(!symmetry_surfaces_match(&make(5.0, 5.0, bounds(5.0), bounds(5.0)), &make(5.0, 5.0, bounds(3.0), bounds(5.0))));
        let plane = PlaneKey { normal: [0, 0, 1], offset: 0 };
        let plane_surface = |bounds: Bounds| SymmetrySurfaces { planes: BTreeMap::from([(plane, bounds)]), cylinders: BTreeMap::new() };
        assert!(symmetry_surfaces_match(&plane_surface(bounds(5.0)), &plane_surface(bounds(5.0))));
        assert!(!symmetry_surfaces_match(&plane_surface(bounds(5.0)), &plane_surface(bounds(4.0))));
    }

    #[test]
    fn symmetry_rejects_blind_hole_mirrored_to_through_hole() {
        use crate::{Arc, Curve, CurveSpec, Cylinder, FaceSpec, Plane, Vertex, build_with_curves};

        // Block x in [0,20], y in [0,5], z in [-10,10] with two Y-axis holes of radius 2:
        // a through hole at (x,z)=(5,-4) and a blind hole at (5,4) drilled from y=0 to y=3.
        // Reflection in z=0 swaps the holes: the infinite cylinders, the blind floor plane y=3
        // and all outer planes match, but the face bounds cannot.
        let id = |name: &str| TopoId::derive(name).finish();
        let mut vertices = Vec::new();
        let mut add = |name: &str, point: Vec3| {
            let v = id(name);
            vertices.push(Vertex { id: v, point });
            v
        };
        let (b00, b10, b11, b01) = (
            add("b00", Vec3::new(0., 0., -10.)),
            add("b10", Vec3::new(20., 0., -10.)),
            add("b11", Vec3::new(20., 0., 10.)),
            add("b01", Vec3::new(0., 0., 10.)),
        );
        let (t00, t10, t11, t01) = (
            add("t00", Vec3::new(0., 5., -10.)),
            add("t10", Vec3::new(20., 5., -10.)),
            add("t11", Vec3::new(20., 5., 10.)),
            add("t01", Vec3::new(0., 5., 10.)),
        );

        let tb_e = add("tb.e", Vec3::new(7., 0., -4.));
        let tb_s = add("tb.s", Vec3::new(5., 0., -6.));
        let tb_w = add("tb.w", Vec3::new(3., 0., -4.));
        let tb_n = add("tb.n", Vec3::new(5., 0., -2.));
        let tt_e = add("tt.e", Vec3::new(7., 5., -4.));
        let tt_n = add("tt.n", Vec3::new(5., 5., -2.));
        let tt_w = add("tt.w", Vec3::new(3., 5., -4.));
        let tt_s = add("tt.s", Vec3::new(5., 5., -6.));

        let bb_e = add("bb.e", Vec3::new(7., 0., 4.));
        let bb_s = add("bb.s", Vec3::new(5., 0., 2.));
        let bb_w = add("bb.w", Vec3::new(3., 0., 4.));
        let bb_n = add("bb.n", Vec3::new(5., 0., 6.));
        let bf_e = add("bf.e", Vec3::new(7., 3., 4.));
        let bf_n = add("bf.n", Vec3::new(5., 3., 6.));
        let bf_w = add("bf.w", Vec3::new(3., 3., 4.));
        let bf_s = add("bf.s", Vec3::new(5., 3., 2.));

        let vx = Vec3::new(1., 0., 0.);
        let vy = Vec3::new(0., 1., 0.);
        let vz = Vec3::new(0., 0., 1.);
        let plane = |origin: Vec3, normal: Vec3| Surface::Plane(Plane { origin, normal });
        let radius = 2.0;
        let cylinder = |origin: Vec3| Surface::Cylinder(Cylinder { origin, axis: -vy, radius, convex: false });
        let mut faces = vec![
            FaceSpec {
                id: id("face.bottom"),
                surface: plane(Vec3::ZERO, -vy),
                loops: vec![vec![b00, b10, b11, b01], vec![tb_e, tb_s, tb_w, tb_n], vec![bb_e, bb_s, bb_w, bb_n]],
            },
            FaceSpec {
                id: id("face.top"),
                surface: plane(Vec3::new(0., 5., 0.), vy),
                loops: vec![vec![t00, t01, t11, t10], vec![tt_e, tt_n, tt_w, tt_s]],
            },
            FaceSpec { id: id("face.floor"), surface: plane(Vec3::new(5., 3., 4.), -vy), loops: vec![vec![bf_e, bf_n, bf_w, bf_s]] },
            FaceSpec { id: id("face.x0"), surface: plane(Vec3::ZERO, -vx), loops: vec![vec![b00, b01, t01, t00]] },
            FaceSpec { id: id("face.x20"), surface: plane(Vec3::new(20., 0., 0.), vx), loops: vec![vec![b10, t10, t11, b11]] },
            FaceSpec { id: id("face.zm10"), surface: plane(Vec3::new(0., 0., -10.), -vz), loops: vec![vec![b00, t00, t10, b10]] },
            FaceSpec { id: id("face.zp10"), surface: plane(Vec3::new(0., 0., 10.), vz), loops: vec![vec![b01, b11, t11, t01]] },
        ];
        let mut curves = Vec::new();
        let arc = |from: TopoId, to: TopoId, center: Vec3, axis: Vec3, curves: &mut Vec<CurveSpec>| {
            curves.push(CurveSpec { from, to, curve: Curve::Arc(Arc { center, axis, radius }) });
        };
        let through_bottom = [[tb_e, tb_s], [tb_s, tb_w], [tb_w, tb_n], [tb_n, tb_e]];
        let through_top = [[tt_e, tt_n], [tt_n, tt_w], [tt_w, tt_s], [tt_s, tt_e]];
        let through_loops = [[tb_e, tt_e, tt_s, tb_s], [tb_s, tt_s, tt_w, tb_w], [tb_w, tt_w, tt_n, tb_n], [tb_n, tt_n, tt_e, tb_e]];
        for k in 0..4 {
            faces.push(FaceSpec {
                id: id(&format!("hole.t.{k}")),
                surface: cylinder(Vec3::new(5., 0., -4.)),
                loops: vec![through_loops[k].to_vec()],
            });
            arc(through_bottom[k][0], through_bottom[k][1], Vec3::new(5., 0., -4.), vy, &mut curves);
            arc(through_top[k][0], through_top[k][1], Vec3::new(5., 5., -4.), -vy, &mut curves);
        }
        let blind_bottom = [[bb_e, bb_s], [bb_s, bb_w], [bb_w, bb_n], [bb_n, bb_e]];
        let blind_floor = [[bf_e, bf_n], [bf_n, bf_w], [bf_w, bf_s], [bf_s, bf_e]];
        let blind_loops = [[bb_e, bf_e, bf_s, bb_s], [bb_s, bf_s, bf_w, bb_w], [bb_w, bf_w, bf_n, bb_n], [bb_n, bf_n, bf_e, bb_e]];
        for k in 0..4 {
            faces.push(FaceSpec { id: id(&format!("hole.b.{k}")), surface: cylinder(Vec3::new(5., 0., 4.)), loops: vec![blind_loops[k].to_vec()] });
            arc(blind_bottom[k][0], blind_bottom[k][1], Vec3::new(5., 0., 4.), vy, &mut curves);
            arc(blind_floor[k][0], blind_floor[k][1], Vec3::new(5., 3., 4.), -vy, &mut curves);
        }
        let body = build_with_curves(vertices, faces, curves).unwrap();
        body.validate().unwrap();
        assert!(body.volume() > 1800.0 && body.volume() < 1950.0, "volume {}", body.volume());
        assert!(!body.symmetric_about_z(0.0), "a blind hole and a through hole cannot mirror each other");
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

    #[test]
    fn cylindrical_section_xy_detailed_tracks_cylinders_and_offset() {
        use crate::{Axis, ProfileLoop, Region, projections_in_frames, revolve};
        let (r_out, r_in, h) = (10.0, 5.0, 8.0);
        let id = |name: &str| TopoId::derive(name).finish();
        let outer = ProfileLoop {
            points: vec![Vec2::new(0., r_in), Vec2::new(h, r_in), Vec2::new(h, r_out), Vec2::new(0., r_out)],
            vertices: vec![[id("v0"), id("v0b")], [id("v1"), id("v1b")], [id("v2"), id("v2b")], [id("v3"), id("v3b")]],
            sides: vec![id("s0"), id("s1"), id("s2"), id("s3")],
            arcs: Vec::new(),
        };
        let region = Region { outer, holes: Vec::new(), caps: [id("cap.bottom"), id("cap.top")] };
        let axis = Axis { origin: Vec3::ZERO, axis: Vec3::new(0., 1., 0.), start: Vec3::new(1., 0., 0.) };
        let body = revolve(&region, &axis, std::f64::consts::TAU).unwrap();
        let at_zero = body.cylindrical_section_xy_detailed(0.0).unwrap();
        assert_eq!(at_zero.rings, body.cylindrical_section_xy(0.0).unwrap());
        let internal: Vec<_> = at_zero.cylinders.iter().filter(|c| c.internal).collect();
        assert_eq!(internal.len(), 1);
        assert!(internal[0].through_axis);
        assert_eq!(internal[0].radius, r_in);
        assert_eq!(internal[0].cut_half_width, r_in);
        assert_eq!(internal[0].y_span, [0.0, h]);
        assert_eq!(internal[0].rim_circle_ids.len(), 2);

        let proj = projections_in_frames(&body, &[crate::STANDARD_FRAMES[0]]).unwrap().into_iter().next().unwrap();
        assert!(
            internal[0].rim_circle_ids.iter().any(|rim_id| proj.projected_circles.contains_key(rim_id)),
            "at least one rim id must match an orthographic projected circle"
        );

        let at_three = body.cylindrical_section_xy_detailed(3.0).unwrap();
        let internal_3: Vec<_> = at_three.cylinders.iter().filter(|c| c.internal).collect();
        assert_eq!(internal_3.len(), 1);
        assert!(!internal_3[0].through_axis);
        assert_eq!(internal_3[0].radius, r_in);
        assert!((internal_3[0].cut_half_width - 4.0).abs() < 1e-12);
    }
}
