//! Orthographic linework on the display mesh, with interval clipping for occlusion.

use std::collections::{BTreeMap, BTreeSet};

use datum_math::{Sign, Vec2, Vec3, orient2d, orient2d_det, orient3d_det, parallel2d};
use rayon::prelude::*;

use crate::{Arc, Body, Box2, BrepError, Ix, Surface, TopoId, Torus, edge_points, face_mesh, in_order, overlap};

type Segment = [Vec2; 2];
type EdgeSegment = (TopoId, Segment);

#[derive(Clone, Copy)]
struct Candidate {
    points: [Vec3; 2],
    incident_faces: [Option<Ix>; 2],
    meridian: bool,
    edge: Option<Ix>,
}

struct Triangle {
    points: [Vec3; 3],
    face: Ix,
    curved: bool,
}

/// A straight model edge that is at least partly visible in the projection.
pub struct ProjectedStraightEdge {
    /// Projections of the two model vertices before visibility clipping.
    pub endpoints: [Vec2; 2],
    /// Visible fragments ordered from the first endpoint.
    pub visible: Vec<[Vec2; 2]>,
}

/// A circular model edge seen along its axis, with visible chords for hit testing.
pub struct ProjectedArc {
    pub center: Vec2,
    pub radius: f64,
    pub start: f64,
    pub sweep: f64,
    pub visible: Vec<[Vec2; 2]>,
}

/// Visible linework and its dimensionable model references, in model millimetres.
pub struct OrthographicProjection {
    pub lines: Vec<[Vec2; 2]>,
    pub straight_edges: BTreeMap<TopoId, ProjectedStraightEdge>,
    pub vertices: BTreeMap<TopoId, Vec2>,
    pub arcs: BTreeMap<TopoId, ProjectedArc>,
    pub arc_centers: BTreeMap<TopoId, Vec2>,
    /// Visible extrema of circular edges, in left, right, bottom, top order.
    pub arc_tangencies: BTreeMap<TopoId, [Option<Vec2>; 4]>,
    /// The two visible straight sides adjoining a circular edge, from their far ends to the arc.
    pub rounded_sides: BTreeMap<TopoId, [EdgeSegment; 2]>,
    /// Circular contours seen along their axis, in model millimetres.
    pub circles: Vec<(Vec2, f64)>,
}

pub fn orthographic_views(body: &Body) -> Result<[Vec<Segment>; 3], BrepError> {
    Ok(orthographic_projections(body)?.map(|view| view.lines))
}

/// Front (from −Y), top (from +Z), and left (from −X), in model millimetres.
/// Each view keeps sharp boundaries and silhouettes and clips lines behind nearer faces.
/// Curved boundaries and surfaces use the kernel's display chord tolerance.
pub fn orthographic_projections(body: &Body) -> Result<[OrthographicProjection; 3], BrepError> {
    let chord = if body.has_curves() { body.chord() } else { 0.0 };
    let meshes = in_order((0..body.faces().len() as Ix).into_par_iter().map(|face| face_mesh(body, face, false, chord)))?;
    let triangles: Vec<_> = meshes
        .iter()
        .enumerate()
        .flat_map(|(face, mesh)| {
            mesh.triangles.iter().map(move |tri| Triangle {
                points: tri.map(|i| mesh.points[i as usize]),
                face: face as Ix,
                curved: body.faces()[face].surface.plane().is_none(),
            })
        })
        .collect();
    let mut edges = Vec::new();
    for (index, edge) in body.edges().iter().enumerate() {
        let half = &body.half_edges()[edge.half as usize];
        let faces = [edge.half, half.twin].map(|h| body.loops()[body.half_edges()[h as usize].loop_ix as usize].face);
        let surfaces = faces.map(|f| &body.faces()[f as usize].surface);
        if surfaces[0] == surfaces[1] || matches!(surfaces.map(|s| s.plane()), [Some(a), Some(b)] if same_direction(a.normal, b.normal)) {
            continue;
        }
        let incident_faces = faces.map(Some);
        edges.extend(edge_points(body, index as Ix, chord).windows(2).map(|p| Candidate {
            points: [p[0], p[1]],
            incident_faces,
            meridian: false,
            edge: Some(index as Ix),
        }));
    }
    let sides = if body.faces().iter().any(|face| face.surface.plane().is_none()) { mesh_sides(&triangles) } else { Vec::new() };
    let sectors: Vec<_> = (0..body.faces().len() as Ix).map(|face| torus_sector(body, face)).collect();
    let view = |project| visible_lines(body, &triangles, &edges, &sides, &sectors, chord, project);
    let (front, (top, left)) =
        rayon::join(|| view(|p| Vec3::new(p.x, p.z, -p.y)), || rayon::join(|| view(|p| p), || view(|p| Vec3::new(-p.y, p.z, -p.x))));
    Ok([front, top, left])
}

fn same_direction(a: Vec3, b: Vec3) -> bool {
    let along = |a: Vec2, b: Vec2| parallel2d(a, Vec2::default(), b, Vec2::default());
    a.dot(b) > 0.0 && along(xy(a), xy(b)) && along(Vec2::new(a.y, a.z), Vec2::new(b.y, b.z)) && along(Vec2::new(a.z, a.x), Vec2::new(b.z, b.x))
}

fn xy(p: Vec3) -> Vec2 {
    Vec2::new(p.x, p.y)
}

fn point_key(p: Vec3) -> [u64; 3] {
    p.to_array().map(|v| (v + 0.0).to_bits())
}

type MeshSide = ([[u64; 3]; 2], usize);

fn mesh_sides(triangles: &[Triangle]) -> Vec<MeshSide> {
    let mut sides = Vec::with_capacity(3 * triangles.len());
    for (index, tri) in triangles.iter().enumerate() {
        let [a, b, c] = tri.points.map(point_key);
        for mut ends in [[a, b], [b, c], [c, a]] {
            ends.sort_unstable();
            if ends[0] != ends[1] {
                sides.push((ends, index));
            }
        }
    }
    sides.sort_unstable();
    sides
}

#[derive(Clone, Copy)]
struct TorusSector {
    surface: Torus,
    meridian: Arc,
    meridian_ends: [Vec3; 2],
    parallel: Arc,
    parallel_ends: [Vec3; 2],
}

fn torus_sector(body: &Body, face: Ix) -> Option<TorusSector> {
    let Surface::Torus(surface) = body.faces()[face as usize].surface else { return None };
    let [loop_ix] = body.face_loops(face).collect::<Vec<_>>().try_into().ok()?;
    let sides = body.loop_half_edges(loop_ix);
    if surface.major == 0.0 || sides.len() != 4 {
        return None;
    }
    let mut parallels = Vec::new();
    let mut meridians = Vec::new();
    for side in sides {
        let edge = &body.edges()[body.half_edges()[side as usize].edge as usize];
        let arc = body.edge_arc(edge)?;
        let half = &body.half_edges()[edge.half as usize];
        let ends = [half.origin, body.half_edges()[half.twin as usize].origin].map(|v| body.point(v));
        if same_direction(arc.axis, surface.axis) || same_direction(arc.axis, -surface.axis) {
            parallels.push((arc, ends));
        } else if arc.axis.dot(surface.axis) == 0.0 {
            // The meridian must be monotone axially. A radial extremum in the normal field
            // inside this arc would give the face an additional silhouette along a parallel.
            let sweep = arc.sweep(ends[0], ends[1]);
            let along = arc.axis.cross(surface.axis);
            let start_radial = (ends[0] - arc.center).dot(along);
            let end_radial = (ends[1] - arc.center).dot(along);
            if sweep > std::f64::consts::PI || start_radial * end_radial < 0.0 {
                return None;
            }
            meridians.push((arc, ends));
        }
    }
    let [(parallel, parallel_ends), _] = parallels.as_slice() else { return None };
    let [(meridian, meridian_ends), _] = meridians.as_slice() else { return None };
    Some(TorusSector { surface, meridian: *meridian, meridian_ends: *meridian_ends, parallel: *parallel, parallel_ends: *parallel_ends })
}

impl TorusSector {
    fn outline(self, project: fn(Vec3) -> Vec3, chord: f64) -> Option<Vec<[Vec3; 2]>> {
        let axis = project(self.surface.axis);
        if axis.z != 0.0 {
            return None;
        }
        let center = project(self.surface.center);
        let radial = Vec3::new(-axis.y, axis.x, 0.0);
        let parallel = Arc { center: project(self.parallel.center), axis: project(self.parallel.axis), ..self.parallel };
        let mut ends = self.parallel_ends.map(project);
        let [a, b] = ends;
        let sweep = parallel.sweep(a, b);
        if sweep > std::f64::consts::PI {
            return None;
        }
        if parallel.axis.dot(axis) < 0.0 {
            ends.swap(0, 1);
        }
        let [u, v] = ends.map(|p| p - parallel.center);
        let from_radial = project(self.meridian.center) - center;
        let from_radial = from_radial * (1.0 / self.surface.major);
        let mut lines = Vec::new();
        for direction in [radial, -radial] {
            // A sector at most half a turn wide contains a direction if it lies on the
            // inward side of both radial ends.
            // Assign a shared boundary direction to the sector starting there.
            let end_side = axis.dot(direction.cross(v));
            if axis.dot(u.cross(direction)) < 0.0 || end_side < 0.0 || (end_side == 0.0 && direction.dot(v) > 0.0) {
                continue;
            }
            let rotate = |p: Vec3| {
                let p = project(p) - center;
                center + axis * p.dot(axis) + direction * p.dot(from_radial)
            };
            let [start, end] = self.meridian_ends;
            let mut prev = rotate(start);
            for point in self.meridian.inner_points(start, end, chord).chain(std::iter::once(end)) {
                let next = rotate(point);
                lines.push([prev, next]);
                prev = next;
            }
        }
        Some(lines)
    }
}

fn visible_lines(
    body: &Body,
    triangles: &[Triangle],
    edges: &[Candidate],
    sides: &[MeshSide],
    sectors: &[Option<TorusSector>],
    chord: f64,
    project: fn(Vec3) -> Vec3,
) -> OrthographicProjection {
    let mut front = Vec::new();
    let mut facing = Vec::with_capacity(triangles.len());
    for tri in triangles {
        let points = tri.points.map(project);
        let [a, b, c] = points.map(xy);
        let faces_eye = orient2d_det(a, b, c) > 0.0;
        facing.push(faces_eye);
        if faces_eye {
            front.push(Triangle { points, ..*tri });
        }
    }
    let mut candidates: Vec<_> = edges.iter().map(|edge| Candidate { points: edge.points.map(project), ..*edge }).collect();
    let mut sector_faces = vec![false; sectors.len()];
    for (face, sector) in sectors.iter().enumerate() {
        let Some(lines) = sector.and_then(|sector| sector.outline(project, chord)) else { continue };
        sector_faces[face] = true;
        candidates.extend(lines.into_iter().map(|points| Candidate { points, incident_faces: [Some(face as Ix), None], meridian: true, edge: None }));
    }
    // A shared mesh side between front and back triangles is a silhouette, including within
    // curved faces where the body has no B-rep edge.
    candidates.extend(sides.chunk_by(|a, b| a.0 == b.0).filter_map(|group| {
        let (ends, first) = group[0];
        (!sector_faces[triangles[first].face as usize]
            && group[1..].iter().any(|&(_, index)| facing[first] != facing[index] && !sector_faces[triangles[index].face as usize]))
        .then(|| Candidate {
            points: ends.map(|key| project(key.map(f64::from_bits).into())),
            incident_faces: [None; 2],
            meridian: false,
            edge: None,
        })
    }));
    candidates.retain(|edge| xy(edge.points[0]) != xy(edge.points[1]));

    let mut hidden = vec![Vec::new(); candidates.len()];
    clip_candidates(&candidates, &front, chord, &mut hidden);
    let mut lines = Vec::new();
    let mut straight_edges = BTreeMap::new();
    let mut vertices = BTreeMap::new();
    let mut visible_edges = BTreeSet::new();
    let mut visible_ends = vec![[false; 2]; body.edges().len()];
    let mut arcs = BTreeMap::new();
    let mut arc_tangencies = BTreeMap::new();
    let mut seen = BTreeSet::new();
    for (edge, intervals) in candidates.iter().zip(&mut hidden) {
        intervals.sort_unstable_by(|a, b| a[0].total_cmp(&b[0]).then(a[1].total_cmp(&b[1])));
        let [a, b] = edge.points.map(xy);
        let at = |t| if t == 1.0 { b } else { Vec2::new(a.x + (b.x - a.x) * t, a.y + (b.y - a.y) * t) };
        let mut emit = |start, end| {
            if start < end {
                let points = [at(start), at(end)];
                if let Some(index) = edge.edge {
                    let source = &body.edges()[index as usize];
                    if let Some(arc) = body.edge_arc(source) {
                        let axis = project(arc.axis);
                        if axis.x == 0.0 && axis.y == 0.0 {
                            let extrema = arc_tangencies.entry(source.id).or_insert([None; 4]);
                            visible_tangencies(xy(project(arc.center)), arc.radius, points, extrema);
                        }
                    }
                }
                let mut key = points.map(|p| [(p.x + 0.0).to_bits(), (p.y + 0.0).to_bits()]);
                key.sort_unstable();
                if key[0] != key[1] && seen.insert(key) {
                    lines.push(points);
                    if let Some(index) = edge.edge {
                        visible_edges.insert(index);
                        let source = &body.edges()[index as usize];
                        if source.curve.is_none() {
                            straight_edges
                                .entry(source.id)
                                .or_insert_with(|| ProjectedStraightEdge { endpoints: [a, b], visible: Vec::new() })
                                .visible
                                .push(points);
                        }
                        let half = &body.half_edges()[source.half as usize];
                        if let Some(arc) = body.edge_arc(source) {
                            let axis = project(arc.axis);
                            if axis.x == 0.0 && axis.y == 0.0 {
                                let target = arcs.entry(source.id).or_insert_with(|| {
                                    let from = body.point(half.origin);
                                    let to = body.point(body.half_edges()[half.twin as usize].origin);
                                    let center = xy(project(arc.center));
                                    let start = xy(project(if axis.z > 0.0 { from } else { to }));
                                    ProjectedArc {
                                        center,
                                        radius: arc.radius,
                                        start: libm::atan2(start.y - center.y, start.x - center.x),
                                        sweep: arc.sweep(from, to),
                                        visible: Vec::new(),
                                    }
                                });
                                target.visible.push(points);
                            }
                        }
                        for (end_index, vertex) in [half.origin, body.half_edges()[half.twin as usize].origin].into_iter().enumerate() {
                            let vertex = &body.vertices()[vertex as usize];
                            let projected = project(vertex.point);
                            if (start == 0.0 && projected == edge.points[0]) || (end == 1.0 && projected == edge.points[1]) {
                                vertices.insert(vertex.id, xy(projected));
                                visible_ends[index as usize][end_index] = true;
                            }
                        }
                    }
                }
            }
        };
        let mut cursor: f64 = 0.0;
        for &[lo, hi] in intervals.iter() {
            emit(cursor, lo);
            cursor = cursor.max(hi);
        }
        emit(cursor, 1.0);
    }
    let mut arc_centers = BTreeMap::new();
    let mut rounded_sides = BTreeMap::new();
    let mut checked_loops = BTreeSet::new();
    let mut circles = Vec::new();
    let mut circular_edges = BTreeSet::new();
    for &index in &visible_edges {
        let edge = &body.edges()[index as usize];
        let Some(arc) = body.edge_arc(edge) else { continue };
        let axis = project(arc.axis);
        if axis.x != 0.0 || axis.y != 0.0 {
            continue;
        }
        let center = xy(project(arc.center));
        arc_centers.insert(edge.id, center);
        let half = &body.half_edges()[edge.half as usize];
        let straight_sides = [edge.half, half.twin].map(|h| {
            let half = &body.half_edges()[h as usize];
            if visible_ends[index as usize] != [true; 2] {
                return None;
            }
            let cycle = body.loop_half_edges(half.loop_ix);
            let prev = if h == cycle.start { cycle.end - 1 } else { h - 1 };
            let before = &body.half_edges()[prev as usize];
            let after = &body.half_edges()[body.next(h) as usize];
            let segment = |side: &crate::HalfEdge, at_arc: Ix, far: Ix| {
                let straight = &body.edges()[side.edge as usize];
                let at_second = at_arc != body.half_edges()[straight.half as usize].origin;
                (straight.curve.is_none() && visible_ends[side.edge as usize][usize::from(at_second)])
                    .then(|| (straight.id, [xy(project(body.point(far))), xy(project(body.point(at_arc)))]))
            };
            Some([segment(before, half.origin, before.origin)?, segment(after, after.origin, body.half_edges()[after.twin as usize].origin)?])
        });
        match straight_sides {
            [Some(a), Some(b)] if a != [b[1], b[0]] => {}
            [Some(sides), _] | [_, Some(sides)] => {
                rounded_sides.insert(edge.id, sides);
            }
            [None, None] => {}
        }
        for loop_ix in [half.loop_ix, body.half_edges()[half.twin as usize].loop_ix] {
            if !checked_loops.insert(loop_ix) {
                continue;
            }
            // The loop closes the arcs by topology. Its radii can differ by rounding.
            let radius = body.loop_half_edges(loop_ix).try_fold(arc.radius, |radius, i| {
                let index = body.half_edges()[i as usize].edge;
                let part = body.edge_arc(&body.edges()[index as usize])?;
                let axis = project(part.axis);
                (part.center == arc.center && axis.x == 0.0 && axis.y == 0.0).then_some(radius.max(part.radius))
            });
            if let Some(radius) = radius {
                let edges = body.loop_half_edges(loop_ix).map(|i| body.half_edges()[i as usize].edge);
                if edges.clone().all(|index| visible_edges.contains(&index)) {
                    circles.push((center, radius));
                }
                circular_edges.extend(edges.map(|index| body.edges()[index as usize].id));
            }
        }
    }
    arcs.retain(|id, _| !circular_edges.contains(id));
    OrthographicProjection { lines, straight_edges, vertices, arcs, arc_centers, arc_tangencies, rounded_sides, circles }
}

fn visible_tangencies(center: Vec2, radius: f64, [mut from, mut to]: Segment, extrema: &mut [Option<Vec2>; 4]) {
    match orient2d(center, from, to) {
        Sign::Zero => return,
        Sign::Negative => std::mem::swap(&mut from, &mut to),
        Sign::Positive => {}
    }
    for (extremum, Vec2 { x, y }) in extrema.iter_mut().zip(Vec2::CARDINALS) {
        let point = Vec2::new(center.x + x * radius, center.y + y * radius);
        if extremum.is_none() && orient2d(center, from, point) != Sign::Negative && orient2d(center, point, to) != Sign::Negative {
            *extremum = Some(point);
        }
    }
}

fn bounds(points: &[Vec3]) -> Box2 {
    points
        .iter()
        .map(|&p| xy(p))
        .fold((xy(points[0]), xy(points[0])), |(a, b), p| (Vec2::new(a.x.min(p.x), a.y.min(p.y)), Vec2::new(b.x.max(p.x), b.y.max(p.y))))
}

fn clip_candidates(candidates: &[Candidate], triangles: &[Triangle], chord: f64, hidden: &mut [Vec<[f64; 2]>]) {
    let edges: Vec<_> = candidates.iter().map(|e| bounds(&e.points)).collect();
    let faces: Vec<_> = triangles.iter().map(|t| bounds(&t.points)).collect();
    let mut events: Vec<_> =
        edges.iter().enumerate().map(|(i, b)| (b.0.x, false, i)).chain(faces.iter().enumerate().map(|(i, b)| (b.0.x, true, i))).collect();
    events.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
    let mut active_edges: Vec<usize> = Vec::new();
    let mut active_faces: Vec<usize> = Vec::new();
    let mut clip = |e: usize, f: usize| {
        if overlap(edges[e], faces[f])
            && let Some(interval) = hidden_interval(&candidates[e], &triangles[f], chord)
        {
            hidden[e].push(interval);
        }
    };
    for (x, face, index) in events {
        if face {
            active_edges.retain(|&e| edges[e].1.x >= x);
            for &e in &active_edges {
                clip(e, index);
            }
            active_faces.push(index);
        } else {
            active_faces.retain(|&f| faces[f].1.x >= x);
            for &f in &active_faces {
                clip(index, f);
            }
            active_edges.push(index);
        }
    }
}

fn hidden_interval(edge: &Candidate, triangle: &Triangle, chord: f64) -> Option<[f64; 2]> {
    let [a, b, c] = triangle.points;
    let incident = edge.incident_faces.contains(&Some(triangle.face));
    if (incident && (!triangle.curved || edge.meridian)) || edge.points.iter().all(|p| triangle.points.contains(p)) {
        return None;
    }
    // A B-rep edge and its incident curved face can be sampled on different chords.
    // Allow for the display chord at that rim. Unrelated faces still clip at their
    // exact mesh depth, including other parts of the body in front of the edge.
    let [start, end] = edge.points.map(|mut p| {
        if incident {
            p.z += chord;
        }
        p
    });
    if start.z.min(end.z) >= a.z.max(b.z).max(c.z) {
        return None;
    }
    // For a CCW projected triangle the volume is positive behind its plane. Clip in the
    // original segment parameter so crossing an occluder can leave two visible pieces.
    let depth = [start, end].map(|p| orient3d_det(a, b, c, p));
    if depth[0].max(depth[1]) <= 0.0 {
        return None;
    }
    let mut interval = [0.0_f64, 1.0_f64];
    for [first, last] in std::iter::once(depth).chain([[a, b], [b, c], [c, a]].map(|[a, b]| [start, end].map(|p| orient2d_det(xy(a), xy(b), xy(p)))))
    {
        if first < 0.0 && last < 0.0 {
            return None;
        }
        if first < 0.0 {
            interval[0] = interval[0].max(first / (first - last));
        } else if last < 0.0 {
            interval[1] = interval[1].min(first / (first - last));
        }
    }
    (interval[0] < interval[1]).then_some(interval)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clips_only_the_middle_of_a_line_behind_a_face() {
        let points = [Vec3::new(-2.0, 0.0, 0.0), Vec3::new(2.0, 0.0, 0.0)];
        let edge = Candidate { points, incident_faces: [None; 2], meridian: false, edge: None };
        let face = Triangle { points: [Vec3::new(-1.0, -1.0, 1.0), Vec3::new(1.0, -1.0, 1.0), Vec3::new(0.0, 1.0, 1.0)], face: 0, curved: false };
        assert_eq!(hidden_interval(&edge, &face, 0.0), Some([0.375, 0.625]));
        let nearer = Candidate { points: points.map(|p| Vec3::new(p.x, p.y, 2.0)), ..edge };
        assert_eq!(hidden_interval(&nearer, &face, 0.0), None);
    }

    #[test]
    fn an_incident_rim_uses_the_mesh_chord_without_ignoring_nearer_surfaces() {
        let points = [Vec3::new(-2.0, 0.0, 0.0), Vec3::new(2.0, 0.0, 0.0)];
        let edge = Candidate { points, incident_faces: [Some(0), None], meridian: false, edge: None };
        let mut face =
            Triangle { points: [Vec3::new(-1.0, -1.0, 0.25), Vec3::new(1.0, -1.0, 0.25), Vec3::new(0.0, 1.0, 0.25)], face: 0, curved: true };
        assert_eq!(hidden_interval(&edge, &face, 0.5), None);
        face.face = 1;
        assert_eq!(hidden_interval(&edge, &face, 0.5), Some([0.375, 0.625]));
    }
}
