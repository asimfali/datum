use mcadr_brep::{
    Arc, Body, BrepError, Curve, CurveSpec, Cylinder, FaceSpec, Plane, ProfileArc, Surface, TopoId, Vertex, build_with_curves, segments_touch,
};
use mcadr_math::{Arc2, Sign, Vec2, Vec3, arcs_touch, orient2d, segment_touches_arc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use crate::sketch::{nearly_parallel, within_rounding};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EdgeMode {
    #[default]
    Fillet,
    Chamfer,
}

/// The first neighbour is the reference side. Angles are in degrees at the first cut.
#[derive(Clone, Copy, Debug)]
pub enum Chamfer {
    Equal(f64),
    Distances(f64, f64),
    Angle(f64, f64),
}

impl Chamfer {
    pub fn points(self, vertex: Vec2, neighbors: [Vec2; 2]) -> Result<[Vec2; 2], BrepError> {
        cut_corner(vertex, neighbors, Cut::Chamfer(self)).map(|(points, _)| points)
    }
}

enum Cut {
    Fillet(f64),
    Chamfer(Chamfer),
}

/// Replace a corner by tangent points on its incoming and outgoing segments.
pub(crate) fn corner(vertex: Vec2, neighbors: [Vec2; 2], size: f64, mode: EdgeMode) -> Result<([Vec2; 2], Option<ProfileArc>), BrepError> {
    let cut = match mode {
        EdgeMode::Chamfer => Cut::Chamfer(Chamfer::Equal(size)),
        EdgeMode::Fillet => Cut::Fillet(size),
    };
    cut_corner(vertex, neighbors, cut)
}

fn cut_corner(vertex: Vec2, neighbors: [Vec2; 2], cut: Cut) -> Result<([Vec2; 2], Option<ProfileArc>), BrepError> {
    let bad = || BrepError::Degenerate("edge finish: invalid corner or size does not fit".into());
    if !vertex.x.is_finite() || !vertex.y.is_finite() {
        return Err(bad());
    }
    let mut units = [Vec2::default(); 2];
    let mut lengths = [0.0; 2];
    for i in 0..2 {
        let d = Vec2::new(neighbors[i].x - vertex.x, neighbors[i].y - vertex.y);
        lengths[i] = libm::hypot(d.x, d.y);
        if !lengths[i].is_finite() || lengths[i] == 0.0 {
            return Err(bad());
        }
        units[i] = Vec2::new(d.x / lengths[i], d.y / lengths[i]);
    }
    let turn = orient2d(neighbors[0], vertex, neighbors[1]);
    if turn == Sign::Zero {
        return Err(bad());
    }
    let dot = (units[0].x * units[1].x + units[0].y * units[1].y).clamp(-1.0, 1.0);
    let cross = (units[0].x * units[1].y - units[0].y * units[1].x).abs();
    let distances = match cut {
        Cut::Chamfer(Chamfer::Equal(a)) => [a; 2],
        Cut::Chamfer(Chamfer::Distances(a, b)) => [a, b],
        Cut::Chamfer(Chamfer::Angle(a, degrees)) => {
            let alpha = degrees.to_radians();
            let beta = libm::atan2(cross, dot);
            if alpha <= 0.0 || alpha + beta >= std::f64::consts::PI || cross == 0.0 {
                return Err(bad());
            }
            // Preserve equal offsets exactly for a 45 degree bevel on a right angle.
            if degrees == 45.0 && dot == 0.0 {
                [a; 2]
            } else {
                // Sine rule, with the third angle supplementary to alpha + beta.
                [a, a * (libm::sin(alpha) / libm::sin(alpha + beta))]
            }
        }
        Cut::Fillet(size) => [size * (1.0 + dot) / cross; 2],
    };
    let mut points = [vertex; 2];
    for (i, d) in distances.into_iter().enumerate() {
        if !d.is_finite() || d <= 0.0 || d >= lengths[i] {
            return Err(bad());
        }
        let p = Vec2::new(vertex.x + d * units[i].x, vertex.y + d * units[i].y);
        if p == vertex || p == neighbors[i] || !p.x.is_finite() || !p.y.is_finite() {
            return Err(bad());
        }
        points[i] = p;
    }
    let arc = match cut {
        Cut::Chamfer(_) => None,
        Cut::Fillet(size) => {
            let n = if turn == Sign::Positive { Vec2::new(units[0].y, -units[0].x) } else { Vec2::new(-units[0].y, units[0].x) };
            Some(ProfileArc { center: Vec2::new(points[0].x + size * n.x, points[0].y + size * n.y), ccw: turn == Sign::Positive })
        }
    };
    Ok((points, arc))
}

fn finish_vertices(feature: TopoId) -> [[TopoId; 2]; 2] {
    [0, 1].map(|i| [0, 1].map(|j| TopoId::derive("edge_finish.vertex").id(feature).index(i).index(j).finish()))
}

fn finish_scope(feature: TopoId, edge: TopoId, count: usize) -> TopoId {
    if count == 1 { feature } else { TopoId::derive("edge_finish.selection").id(feature).id(edge).finish() }
}

/// The two new cap edges for each target returned by edge_finish_targets.
pub fn edge_finish_cap_edges(feature: TopoId, targets: &[TopoId]) -> impl Iterator<Item = TopoId> + '_ {
    targets.iter().flat_map(move |&edge| finish_vertices(finish_scope(feature, edge, targets.len())).map(|[a, b]| TopoId::edge(a, b)))
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Second {
    Length(f64),
    Angle(f64),
}

impl Second {
    /// Compute in reference-face order, return in the original loop order.
    pub(crate) fn points(self, size: f64, at: Vec2, mut neighbors: [Vec2; 2], base: usize) -> Result<[Vec2; 2], BrepError> {
        let chamfer = match self {
            Self::Length(b) => Chamfer::Distances(size, b),
            Self::Angle(degrees) => Chamfer::Angle(size, degrees),
        };
        neighbors.swap(0, base);
        let mut points = chamfer.points(at, neighbors)?;
        points.swap(0, base);
        Ok(points)
    }
}

type Bases = BTreeMap<TopoId, TopoId>;

pub(crate) fn asymmetric(
    mode: EdgeMode,
    second: Option<f64>,
    angle_deg: Option<f64>,
    base_faces: &BTreeMap<String, String>,
    edges: &[TopoId],
) -> Result<Option<(Second, Bases)>, BrepError> {
    let dim = match (mode, second, angle_deg) {
        (_, None, None) if base_faces.is_empty() => return Ok(None),
        (EdgeMode::Chamfer, Some(n), None) => Second::Length(n),
        (EdgeMode::Chamfer, None, Some(n)) => Second::Angle(n),
        _ => return Err(BrepError::Invalid("edge finish: only a chamfer takes base_faces and either second or angle_deg".into())),
    };
    let mut bases = Bases::new();
    for (edge, face) in base_faces {
        let id = |v: &str| TopoId::parse(v).ok_or_else(|| BrepError::Invalid(format!("edge finish: invalid topology ID {v}")));
        if bases.insert(id(edge)?, id(face)?).is_some() {
            return Err(BrepError::Invalid("edge finish: repeated base for one edge".into()));
        }
    }
    if bases.len() != edges.len() || edges.iter().any(|id| !bases.contains_key(id)) {
        return Err(BrepError::LostReference("edge finish: select one adjacent base face for each edge".into()));
    }
    Ok(Some((dim, bases)))
}

/// Finish a straight edge where two planes meet between parallel end faces.
pub(crate) fn finish(feature: TopoId, body: &Body, edge: TopoId, size: f64, mode: EdgeMode) -> Result<Body, BrepError> {
    finish_one(feature, body, edge, size, mode, None)
}

fn finish_one(feature: TopoId, body: &Body, edge: TopoId, size: f64, mode: EdgeMode, extra: Option<(Second, TopoId)>) -> Result<Body, BrepError> {
    let bad = || BrepError::Unsupported("edge finish: expected a convex straight edge between parallel planar caps".into());
    let selected =
        body.edges().iter().find(|e| e.id == edge).ok_or_else(|| BrepError::LostReference(format!("edge finish: missing edge {edge:?}")))?;
    if body.edge_curve(selected).is_some() {
        return Err(bad());
    }
    let half = body.half_edges()[selected.half as usize];
    let twin = body.half_edges()[half.twin as usize];
    let ends = [half.origin, twin.origin];
    let positions = ends.map(|v| body.point(v));
    let delta = positions[1] - positions[0];
    let height = libm::sqrt(delta.dot(delta));
    if !height.is_finite() || height <= 0.0 {
        return Err(bad());
    }
    let z = delta * (1.0 / height);
    let side_faces = [half, twin].map(|h| body.loops()[h.loop_ix as usize].face as usize);
    for &f in &side_faces {
        let plane = body.faces()[f].surface.plane().ok_or_else(bad)?;
        if !within_rounding(plane.normal.dot(z), libm::sqrt(plane.normal.dot(plane.normal))) {
            return Err(bad());
        }
    }
    // Each endpoint must have exactly one end cap and no other incident faces.
    let mut caps = [0usize; 2];
    let mut neighbors = [[0u32; 2]; 2];
    for k in 0..2 {
        let mut found = Vec::new();
        for (i, f) in body.faces().iter().enumerate() {
            if side_faces.contains(&i) {
                continue;
            }
            for l in f.first_loop..f.first_loop + f.loop_count {
                let hs: Vec<_> = body.loop_half_edges(l).collect();
                if let Some(at) = hs.iter().position(|&h| body.half_edges()[h as usize].origin == ends[k]) {
                    found.push((i, hs, at));
                }
            }
        }
        if found.len() != 1 {
            return Err(bad());
        }
        let (face, hs, at) = &found[0];
        let plane = body.faces()[*face].surface.plane().ok_or_else(bad)?;
        if !nearly_parallel(plane.normal, z) {
            return Err(bad());
        }
        caps[k] = *face;
        let prev = hs[(*at + hs.len() - 1) % hs.len()];
        let next = hs[*at];
        if body.edge_curve(&body.edges()[body.half_edges()[prev as usize].edge as usize]).is_some()
            || body.edge_curve(&body.edges()[body.half_edges()[next as usize].edge as usize]).is_some()
        {
            return Err(bad());
        }
        neighbors[k] = [body.half_edges()[prev as usize].origin, body.half_edges()[body.next(next) as usize].origin];
    }
    if caps[0] == caps[1] {
        return Err(bad());
    }
    let d = body.point(neighbors[0][1]) - positions[0];
    let len = libm::sqrt(d.dot(d));
    if len <= 0.0 || !within_rounding(d.dot(z), len) {
        return Err(bad());
    }
    let x = d * (1.0 / len);
    let y = z.cross(x);
    let project = |v: Vec3| Vec2::new(v.dot(x), v.dot(y));
    let n0 = neighbors[0].map(|v| project(body.point(v) - positions[0]));
    let local = |p: Vec2| x * p.x + y * p.y;
    // Match both end-cap neighbours by their corresponding side face.
    let side_of = |endpoint: u32, neighbor: u32| -> Result<usize, BrepError> {
        let id = body.vertices()[neighbor as usize].id;
        let origin = body.vertices()[endpoint as usize].id;
        side_faces
            .iter()
            .copied()
            .find(|&f| {
                body.face_spec(f as u32)
                    .loops
                    .iter()
                    .any(|l| (0..l.len()).any(|i| (l[i] == id && l[(i + 1) % l.len()] == origin) || (l[i] == origin && l[(i + 1) % l.len()] == id)))
            })
            .ok_or_else(bad)
    };
    let side = [side_of(ends[0], neighbors[0][0])?, side_of(ends[0], neighbors[0][1])?];
    if side[0] == side[1] {
        return Err(bad());
    }
    let (cuts, arc) = if let Some((dim, base)) = extra {
        let ids = side.map(|i| body.faces()[i].id);
        let index = ids
            .iter()
            .position(|&id| id == base)
            .ok_or_else(|| BrepError::LostReference(format!("edge finish: base face {base:?} is not adjacent to edge {edge:?}")))?;
        (dim.points(size, Vec2::default(), n0, index)?, None)
    } else {
        corner(Vec2::default(), n0, size, mode)?
    };
    let map = [side_of(ends[1], neighbors[1][0])?, side_of(ends[1], neighbors[1][1])?];
    if map != [side[1], side[0]] {
        return Err(bad());
    }
    for j in 0..2 {
        let a = body.point(neighbors[0][j]) - positions[0];
        let b = body.point(neighbors[1][1 - j]) - positions[1];
        // Both caps must leave along the same side face, but their segments can
        // end at different distances, as on either side of a sharp sheet bend.
        if a.dot(b) <= 0.0 || !nearly_parallel(a, b) {
            return Err(bad());
        }
        let cut = cuts[j];
        if cut.x * cut.x + cut.y * cut.y >= b.dot(b) {
            return Err(BrepError::Degenerate("edge finish: size does not fit both caps".into()));
        }
        let plane = body.faces()[side[1 - j]].surface.plane().ok_or_else(bad)?;
        if a.dot(plane.normal) >= 0.0 {
            return Err(bad());
        }
    }
    // The selected edge defines +Z. Cap 0 is viewed along that axis; Arc2 always
    // describes a counterclockwise arc, so reverse endpoints for clockwise arcs.
    let new_arc = arc.map(|a| {
        let [from, to] = if a.ccw { cuts } else { [cuts[1], cuts[0]] };
        Arc2 { center: a.center, from, to }
    });
    for k in 0..2 {
        for lp in body.face_loops(caps[k] as u32) {
            for h in body.loop_half_edges(lp) {
                let he = body.half_edges()[h as usize];
                let next = body.half_edges()[body.next(h) as usize];
                if he.origin == ends[k] || next.origin == ends[k] {
                    continue;
                }
                let a = project(body.point(he.origin) - positions[k]);
                let b = project(body.point(next.origin) - positions[k]);
                let edge = &body.edges()[he.edge as usize];
                let touches = if let Some(curve) = body.edge_curve(edge) {
                    let circle = curve.arc().ok_or_else(bad)?;
                    if !nearly_parallel(circle.axis, z) {
                        return Err(bad());
                    }
                    let forward = edge.half == h;
                    let ccw = (circle.axis.dot(z) > 0.0) == forward;
                    let [from, to] = if ccw { [a, b] } else { [b, a] };
                    let old_arc = Arc2 { center: project(circle.center - positions[k]), from, to };
                    new_arc.as_ref().map_or_else(|| segment_touches_arc(cuts[0], cuts[1], &old_arc), |new| arcs_touch(new, &old_arc))
                } else {
                    new_arc.as_ref().map_or_else(|| segments_touch(cuts[0], cuts[1], a, b), |new| segment_touches_arc(a, b, new))
                };
                if touches {
                    return Err(BrepError::Degenerate("edge finish: size intersects another boundary".into()));
                }
            }
        }
    }
    let ids = finish_vertices(feature);
    let mut vertices: Vec<_> = body.vertices().iter().filter(|v| !ends.iter().any(|&i| body.vertices()[i as usize].id == v.id)).copied().collect();
    for k in 0..2 {
        for j in 0..2 {
            vertices.push(Vertex { id: ids[k][j], point: positions[k] + local(cuts[j]) });
        }
    }
    let old = ends.map(|i| body.vertices()[i as usize].id);
    let mut faces: Vec<_> = (0..body.faces().len()).map(|i| body.face_spec(i as u32)).collect();
    for (f, face) in faces.iter_mut().enumerate() {
        for boundary in &mut face.loops {
            for k in 0..2 {
                if let Some(at) = boundary.iter().position(|&v| v == old[k]) {
                    if f == caps[k] {
                        let replacement = if k == 0 { [ids[k][0], ids[k][1]] } else { [ids[k][1], ids[k][0]] };
                        boundary.splice(at..=at, replacement);
                    } else if let Some(j) = side.iter().position(|&s| s == f) {
                        boundary[at] = ids[k][j];
                    } else {
                        return Err(bad());
                    }
                }
            }
        }
    }
    let surface = if let Some(a) = arc {
        Surface::Cylinder(Cylinder { origin: positions[0] + local(a.center), axis: z, radius: size, convex: true })
    } else {
        let a = positions[0] + local(cuts[0]);
        let b = positions[0] + local(cuts[1]);
        Surface::Plane(Plane { origin: a, normal: (a - b).cross(z) })
    };
    faces.push(FaceSpec {
        id: TopoId::derive("edge_finish.face").id(feature).finish(),
        surface,
        loops: vec![vec![ids[0][1], ids[0][0], ids[1][0], ids[1][1]]],
    });
    let mut curves = body.curve_specs();
    if let Some(a) = arc {
        for k in 0..2 {
            curves.push(CurveSpec {
                from: ids[k][0],
                to: ids[k][1],
                curve: Curve::Arc(Arc { center: positions[k] + local(a.center), axis: if a.ccw { z } else { z * -1.0 }, radius: size }),
            });
        }
    }
    let result = build_with_curves(vertices, faces, curves)?;
    crate::validated(&result)?;
    Ok(result)
}

/// Return the straight corner edges normal to a planar face, in its outer boundary order.
/// Inner loops are omitted from selection. Vertices on curved runs and cylinder seams are
/// skipped, so the face can select the remaining corners of a flange.
pub fn edge_finish_face(body: &Body, face: TopoId) -> Result<Vec<TopoId>, BrepError> {
    let bad = || BrepError::Unsupported("edge finish: expected an unambiguous planar face with straight convex corners".into());
    let cap = body.faces().iter().find(|f| f.id == face).ok_or_else(bad)?;
    let normal = cap.surface.plane().ok_or_else(bad)?.normal;
    let boundary: Vec<_> = body.loop_half_edges(cap.first_loop).collect();
    if boundary.len() < 3 {
        return Err(bad());
    }
    let mut result = Vec::with_capacity(boundary.len());
    for (at, &h) in boundary.iter().enumerate() {
        let half = body.half_edges()[h as usize];
        let vertex = half.origin;
        // A fillet arc and the straight seam of a sheet bend both leave these vertices
        // without a planar corner to finish through the thickness (D296).
        let around = [(at + boundary.len() - 1) % boundary.len(), at];
        let at_curve = around.into_iter().any(|i| {
            let h = body.half_edges()[boundary[i] as usize];
            let twin = body.half_edges()[h.twin as usize];
            let adjacent = body.loops()[twin.loop_ix as usize].face as usize;
            body.edge_curve(&body.edges()[h.edge as usize]).is_some() || matches!(body.faces()[adjacent].surface, Surface::Cylinder(_))
        });
        if at_curve {
            continue;
        }
        let candidates: Vec<_> = body
            .edges()
            .iter()
            .filter(|edge| {
                if body.edge_curve(edge).is_some() {
                    return false;
                }
                let a = body.half_edges()[edge.half as usize].origin;
                let b = body.half_edges()[body.half_edges()[edge.half as usize].twin as usize].origin;
                let other = if a == vertex {
                    b
                } else if b == vertex {
                    a
                } else {
                    return false;
                };
                let d = body.point(other) - body.point(vertex);
                d.dot(d) > 0.0 && nearly_parallel(d, normal)
            })
            .collect();
        if candidates.len() != 1 {
            return Err(bad());
        }
        let selected = candidates[0];
        let half = body.half_edges()[selected.half as usize];
        let twin = body.half_edges()[half.twin as usize];
        let side = [half, twin].map(|h| body.loops()[h.loop_ix as usize].face as usize);
        if side[0] == side[1] || side.iter().any(|&i| body.faces()[i].surface.plane().is_none()) {
            return Err(bad());
        }
        let previous = body.half_edges()[boundary[(at + boundary.len() - 1) % boundary.len()] as usize].origin;
        let following = body.half_edges()[body.next(h) as usize].origin;
        let directions = [body.point(previous) - body.point(vertex), body.point(following) - body.point(vertex)];
        for f in side {
            let normal = body.faces()[f].surface.plane().ok_or_else(bad)?.normal;
            let normal_len = libm::sqrt(normal.dot(normal));
            let dots = directions.map(|d| (d.dot(normal), libm::sqrt(d.dot(d)) * normal_len));
            if dots.iter().filter(|&&(v, scale)| within_rounding(v, scale)).count() != 1
                || dots.iter().any(|&(v, scale)| v > 0.0 && !within_rounding(v, scale))
            {
                return Err(bad());
            }
        }
        result.push(selected.id);
    }
    if result.is_empty() {
        return Err(BrepError::Unsupported("edge finish: the face has no straight corners left".into()));
    }
    Ok(result)
}

/// The planar caps the `faces` form of an `EdgeFinish` may take, each with its corner edges:
/// the caps that pass the `edge_finish_face` rule. The scene lights a cap by this, so what is
/// lit is what will build; a cap partly rounded is offered with its remaining corners, a cap
/// with none is not offered at all (D296).
pub fn edge_finish_caps(body: &Body) -> Vec<(TopoId, Vec<TopoId>)> {
    body.faces().iter().filter_map(|f| edge_finish_face(body, f.id).ok().map(|corners| (f.id, corners))).collect()
}

/// Resolve the union of selected edges and face corners, minus excluded edge IDs.
pub fn edge_finish_targets(
    body: &Body,
    edge: &str,
    edges: &[String],
    face: &str,
    faces: &[String],
    exclude_edges: &[String],
) -> Result<Vec<TopoId>, BrepError> {
    let id = |value: &str| TopoId::parse(value).ok_or_else(|| BrepError::Invalid(format!("`{value}` is not a topology ID")));
    let mut result = Vec::new();
    if !edge.is_empty() {
        result.push(id(edge)?);
    }
    for edge in edges {
        result.push(id(edge)?);
    }
    for face in std::iter::once(face).filter(|face| !face.is_empty()).chain(faces.iter().map(String::as_str)) {
        result.extend(edge_finish_face(body, id(face)?)?);
    }
    let excluded = exclude_edges.iter().map(|edge| id(edge)).collect::<Result<Vec<_>, _>>()?;
    result.retain(|edge| !excluded.contains(edge));
    result.sort_unstable();
    result.dedup();
    if result.is_empty() {
        return Err(BrepError::Invalid("edge finish: no edges selected".into()));
    }
    Ok(result)
}

/// Finish a set atomically. A one-edge operation keeps the historical topology IDs;
/// multiple edges get stable namespaces derived from their original edge IDs.
pub(crate) fn finish_set(
    feature: TopoId,
    body: &Body,
    edges: &[TopoId],
    size: f64,
    mode: EdgeMode,
    extra: Option<(Second, &Bases)>,
) -> Result<Body, BrepError> {
    let mut edges = edges.to_vec();
    edges.sort_unstable();
    edges.dedup();
    if edges.is_empty() {
        return Err(BrepError::Invalid("edge finish: no edges selected".into()));
    }
    let apply = |body: &Body, edge| {
        let scoped = finish_scope(feature, edge, edges.len());
        if let Some((dim, bases)) = extra {
            let base = *bases.get(&edge).ok_or_else(|| BrepError::LostReference(format!("edge finish: missing base for {edge:?}")))?;
            finish_one(scoped, body, edge, size, mode, Some((dim, base)))
        } else {
            finish(scoped, body, edge, size, mode)
        }
    };
    let mut result = apply(body, edges[0])?;
    for &edge in &edges[1..] {
        result = apply(&result, edge)?;
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use mcadr_brep::cuboid;

    #[test]
    fn chamfer_dimensions_follow_the_reference_side() {
        let v = Vec2::default();
        let x = Vec2::new(10., 0.);
        let y = Vec2::new(0., 10.);
        let pair = Chamfer::Distances(2., 5.);
        assert_eq!(pair.points(v, [x, y]).unwrap(), [Vec2::new(2., 0.), Vec2::new(0., 5.)]);
        assert_eq!(pair.points(v, [y, x]).unwrap(), [Vec2::new(0., 2.), Vec2::new(5., 0.)]);
        for sign in [-1., 1.] {
            for (dx, expected) in [(0., libm::sqrt(3.)), (10., 1.5 / libm::sin(75_f64.to_radians()))] {
                let [a, b] = Chamfer::Angle(3., 30.).points(v, [x, Vec2::new(dx, sign * 10.)]).unwrap();
                assert_eq!(a, Vec2::new(3., 0.));
                assert!((libm::hypot(b.x, b.y) - expected).abs() < 8. * f64::EPSILON);
                assert_eq!(b.y.signum(), sign);
            }
        }
        for d in [0., -1., f64::NAN, f64::INFINITY, 90., 120.] {
            assert!(Chamfer::Angle(2., d).points(v, [x, y]).is_err());
            assert!(Chamfer::Distances(2., d).points(v, [x, y]).is_err());
        }
        assert!(Chamfer::Angle(3., 80.).points(v, [x, y]).is_err());
        assert!(Chamfer::Distances(2., 10.).points(v, [x, y]).is_err());
    }

    #[test]
    fn face_selection_and_atomic_multiple_finish() {
        let id = TopoId::derive("edge_finish.test").finish();
        let body = cuboid(id, Vec3::new(0.0, 0.0, 0.0), Vec3::new(10.0, 8.0, 2.0)).unwrap();
        let face = body.faces().iter().find(|f| f.surface.plane().is_some_and(|p| p.normal.z > 0.0)).unwrap().id;
        let edges = edge_finish_face(&body, face).unwrap();
        assert_eq!(edges.len(), 4);
        for mode in [EdgeMode::Fillet, EdgeMode::Chamfer] {
            let result = finish_set(id, &body, &edges, 1.0, mode, None).unwrap();
            result.validate().unwrap();
            let mut reversed = edges.clone();
            reversed.reverse();
            reversed.push(edges[0]);
            assert_eq!(result.hash(), finish_set(id, &body, &reversed, 1.0, mode, None).unwrap().hash());
            assert_eq!(
                finish(id, &body, edges[0], 1.0, mode).unwrap().hash(),
                finish_set(id, &body, &[edges[0], edges[0]], 1.0, mode, None).unwrap().hash()
            );
            assert!(finish_set(id, &body, &edges, 5.0, mode, None).is_err());
        }
    }

    /// A cap a finish already rounded has curves in its boundary and is not offered again:
    /// the scene lights a cap by `edge_finish_caps`, and a click on it must not break the body.
    #[test]
    fn a_rounded_cap_is_not_offered_again() {
        let id = TopoId::derive("edge_finish.test").finish();
        let body = cuboid(id, Vec3::new(0.0, 0.0, 0.0), Vec3::new(10.0, 8.0, 2.0)).unwrap();
        let top = body.faces().iter().find(|f| f.surface.plane().is_some_and(|p| p.normal.z > 0.0)).unwrap().id;
        let caps: Vec<_> = edge_finish_caps(&body).iter().map(|(id, _)| *id).collect();
        assert!(caps.contains(&top), "an untouched cap is offered");
        let rounded = finish_set(id, &body, &edge_finish_face(&body, top).unwrap(), 1.2, EdgeMode::Fillet, None).unwrap();
        let caps: Vec<_> = edge_finish_caps(&rounded).iter().map(|(id, _)| *id).collect();
        assert!(!caps.contains(&top), "a cap with no corners left is not offered");
        assert!(edge_finish_face(&rounded, top).is_err(), "and does not pass the rule itself");
    }

    /// A cap partly rounded is offered with its remaining corners: one corner finished by hand
    /// does not block the face (D296).
    #[test]
    fn a_partly_rounded_cap_finishes_its_remaining_corners() {
        let id = TopoId::derive("edge_finish.test").finish();
        let body = cuboid(id, Vec3::new(0.0, 0.0, 0.0), Vec3::new(10.0, 8.0, 2.0)).unwrap();
        let top = body.faces().iter().find(|f| f.surface.plane().is_some_and(|p| p.normal.z > 0.0)).unwrap().id;
        let corners = edge_finish_face(&body, top).unwrap();
        assert_eq!(corners.len(), 4);
        // One corner edge removes one corner from the top cap.
        let partly = finish_set(id, &body, &corners[..1], 1.2, EdgeMode::Fillet, None).unwrap();
        let left = edge_finish_face(&partly, top).unwrap();
        assert_eq!(left.len(), 3, "the cap is offered with its remaining corners");
        let caps: Vec<_> = edge_finish_caps(&partly).iter().map(|(id, _)| *id).collect();
        assert!(caps.contains(&top), "the partly rounded cap is offered");
        let again = finish_set(id, &partly, &left, 1.2, EdgeMode::Fillet, None).unwrap();
        assert!(edge_finish_face(&again, top).is_err(), "the last corners gone, the cap is refused");
    }
}
