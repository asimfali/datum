//! Orthographic linework on the display mesh, with interval clipping for occlusion.

use std::collections::{BTreeMap, BTreeSet};

use datum_math::{Sign, Vec2, Vec3, orient2d, orient2d_det, orient3d_coords, orient3d_det, parallel2d};
use rayon::prelude::*;

use crate::{Arc, Body, Box2, BrepError, Ix, Surface, TopoId, Torus, edge_points, face_mesh, in_order, overlap};

type Segment = [Vec2; 2];
type EdgeSegment = (TopoId, Segment);

#[derive(Clone, Copy)]
struct Candidate {
    points: [Vec3; 2],
    incident_faces: [Option<Ix>; 2],
    silhouette_faces: [Option<Ix>; 2],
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

/// A closed circular edge loop seen along its axis, in model millimetres.
pub struct ProjectedCircle {
    pub center: Vec2,
    pub radius: f64,
    pub visible: Vec<[Vec2; 2]>,
}

/// A circular cylinder whose axis lies in the view plane, with visible silhouette segments.
pub struct ProjectedCylinder {
    pub axis_origin: Vec2,
    pub axis_dir: Vec2,
    pub radius: f64,
    /// Visible silhouette segments on +normal and -normal sides of `axis_dir`.
    pub visible_sides: [Vec<[Vec2; 2]>; 2],
}

/// Visible linework and its dimensionable model references, in model millimetres.
pub struct OrthographicProjection {
    pub lines: Vec<[Vec2; 2]>,
    /// Model edge of each visible fragment, absent for generated outlines.
    pub line_sources: Vec<Option<TopoId>>,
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
    pub projected_circles: BTreeMap<TopoId, ProjectedCircle>,
    /// Fully visible circular hole rims and the front-facing planar faces they pierce.
    pub hole_faces: BTreeMap<TopoId, TopoId>,
    pub cylinders: BTreeMap<TopoId, ProjectedCylinder>,
    pub spheres: BTreeSet<TopoId>,
}

pub fn orthographic_views(body: &Body) -> Result<[Vec<Segment>; 3], BrepError> {
    Ok(orthographic_projections(body)?.map(|view| view.lines))
}

/// Orthonormal [right, up, towards the viewer] axes in front, top, left, back,
/// bottom and right order. Depth increases towards the viewer.
pub const STANDARD_FRAMES: [[Vec3; 3]; 6] = {
    const X: Vec3 = Vec3::new(1., 0., 0.);
    const Y: Vec3 = Vec3::new(0., 1., 0.);
    const Z: Vec3 = Vec3::new(0., 0., 1.);
    const NEG_X: Vec3 = Vec3::new(-1., 0., 0.);
    const NEG_Y: Vec3 = Vec3::new(0., -1., 0.);
    const NEG_Z: Vec3 = Vec3::new(0., 0., -1.);
    [[X, Z, NEG_Y], [X, Y, Z], [NEG_Y, Z, NEG_X], [NEG_X, Z, Y], [X, NEG_Y, NEG_Z], [Y, Z, X]]
};

/// Front (from −Y), top (from +Z), and left (from −X), in model millimetres.
/// Each view keeps sharp boundaries and silhouettes and clips lines behind nearer faces.
/// Curved boundaries and surfaces use the kernel's display chord tolerance.
pub fn orthographic_projections(body: &Body) -> Result<[OrthographicProjection; 3], BrepError> {
    projections_in_frames(body, &STANDARD_FRAMES[..3])?.try_into().map_err(|_| BrepError::Invalid("expected three projections".into()))
}

/// One projection per right-handed orthonormal [right, up, towards the viewer]
/// frame, in input order. Mesh and edge preparation are shared across frames.
pub fn projections_in_frames(body: &Body, frames: &[[Vec3; 3]]) -> Result<Vec<OrthographicProjection>, BrepError> {
    if frames.is_empty() {
        return Ok(Vec::new());
    }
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
        // Adjacent torus patches sharing the generating circle's centre line
        // and an edge have the same minor radius, even when reconstructed from
        // different endpoints of a split sketch arc.
        let torus_seam = matches!(surfaces, [Surface::Torus(a), Surface::Torus(b)]
            if a.center == b.center && a.axis == b.axis && a.major == b.major && a.convex == b.convex);
        if torus_seam || surfaces[0] == surfaces[1] || matches!(surfaces.map(|s| s.plane()), [Some(a), Some(b)] if same_direction(a.normal, b.normal))
        {
            continue;
        }
        let incident_faces = faces.map(Some);
        edges.extend(edge_points(body, index as Ix, chord).windows(2).map(|p| Candidate {
            points: [p[0], p[1]],
            incident_faces,
            silhouette_faces: [None; 2],
            meridian: false,
            edge: Some(index as Ix),
        }));
    }
    let sides = if body.faces().iter().any(|face| face.surface.plane().is_none()) { mesh_sides(&triangles) } else { Vec::new() };
    let sectors: Vec<_> = (0..body.faces().len() as Ix).map(|face| torus_sector(body, face)).collect();
    Ok(frames
        .par_iter()
        .map(|&[right, up, eye]| {
            let project = |p: Vec3| Vec3::new(p.dot(right), p.dot(up), p.dot(eye));
            visible_lines(body, &triangles, &edges, &sides, &sectors, chord, project)
        })
        .collect())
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
            // At an axial extremum the silhouette can also follow a parallel.
            let sweep = arc.sweep(ends[0], ends[1]);
            let side_of_diameter = |p| orient3d_coords(arc.axis, surface.axis, p - arc.center, Vec3::default());
            let [a, b] = ends.map(side_of_diameter);
            let mut ends = ends;
            if sweep > std::f64::consts::PI || (a != b && a != Sign::Zero && b != Sign::Zero) {
                // In a full annular groove the lips hide the returning branches.
                // Reflect each overhanging lip about the circle's axial diameter
                // to start the visible inner arc at exactly the same station.
                let twin = body.half_edges()[side as usize].twin;
                let neighbour = body.loops()[body.half_edges()[twin as usize].loop_ix as usize].face;
                let radial = (arc.center - surface.center) * (1.0 / surface.major);
                // The oriented chord must run in the direction of the inner branch.
                let travel = orient3d_coords(ends[1] - ends[0], radial, arc.axis, Vec3::default());
                if surface.convex
                    || surface.major <= surface.minor
                    || body.faces()[neighbour as usize].surface != Surface::Torus(surface)
                    || travel != Sign::Positive
                {
                    return None;
                }
                let outward = orient3d_coords(arc.axis, surface.axis, radial, Vec3::default());
                for (p, side) in ends.iter_mut().zip([a, b]) {
                    if side == outward {
                        *p = *p - radial * (2.0 * (*p - arc.center).dot(radial));
                    }
                }
            }
            meridians.push((arc, ends));
        }
    }
    let [(parallel, parallel_ends), _] = parallels.as_slice() else { return None };
    let [(meridian, meridian_ends), _] = meridians.as_slice() else { return None };
    Some(TorusSector { surface, meridian: *meridian, meridian_ends: *meridian_ends, parallel: *parallel, parallel_ends: *parallel_ends })
}

impl TorusSector {
    fn outline(self, project: impl Fn(Vec3) -> Vec3 + Copy, chord: f64) -> Option<Vec<[Vec3; 2]>> {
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
    project: impl Fn(Vec3) -> Vec3 + Copy,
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
        candidates.extend(lines.into_iter().map(|points| Candidate {
            points,
            incident_faces: [Some(face as Ix), None],
            silhouette_faces: [None; 2],
            meridian: true,
            edge: None,
        }));
    }
    let mut sphere_group: Vec<Option<u32>> = vec![None; body.faces().len()];
    let mut next_sphere_group = 0_u32;
    let mut sphere_groups_3d: BTreeMap<([u64; 3], u64), Vec<Ix>> = BTreeMap::new();
    for (face_ix, face) in body.faces().iter().enumerate() {
        let Surface::Torus(t) = face.surface else { continue };
        if t.major != 0.0 || t.minor <= 0.0 {
            continue;
        }
        let key = ([(t.center.x + 0.0).to_bits(), (t.center.y + 0.0).to_bits(), (t.center.z + 0.0).to_bits()], (t.minor + 0.0).to_bits());
        sphere_groups_3d.entry(key).or_default().push(face_ix as Ix);
    }
    for (_, group_faces) in sphere_groups_3d {
        let face_set: BTreeSet<Ix> = group_faces.iter().copied().collect();
        let closed = !group_faces.is_empty()
            && group_faces.iter().all(|&face| {
                body.face_loops(face).all(|loop_ix| {
                    body.loop_half_edges(loop_ix).all(|h| {
                        let twin = body.half_edges()[h as usize].twin;
                        let twin_face = body.loops()[body.half_edges()[twin as usize].loop_ix as usize].face;
                        face_set.contains(&twin_face)
                    })
                })
            });
        if !closed {
            continue;
        }
        let first_face = group_faces[0];
        let Surface::Torus(t) = body.faces()[first_face as usize].surface else { continue };
        let group_id = next_sphere_group;
        next_sphere_group += 1;
        for &face in &group_faces {
            sector_faces[face as usize] = true;
            sphere_group[face as usize] = Some(group_id);
        }
        let center3 = project(t.center);
        let radius = t.minor;
        let half = libm::acos((1.0 - chord / radius).clamp(-1.0, 1.0));
        let steps = if half > 0.0 { (std::f64::consts::PI / half).ceil() as usize } else { 64 }.clamp(32, 512);
        let mut prev = Vec3::new(center3.x + radius, center3.y, center3.z);
        for i in 1..=steps {
            let angle = (i as f64) * std::f64::consts::TAU / (steps as f64);
            let (sin, cos) = libm::sincos(angle);
            let next = Vec3::new(center3.x + radius * cos, center3.y + radius * sin, center3.z);
            candidates.push(Candidate {
                points: [prev, next],
                incident_faces: [Some(first_face), None],
                silhouette_faces: [Some(first_face), None],
                meridian: true,
                edge: None,
            });
            prev = next;
        }
    }
    // A shared mesh side between front and back triangles is a silhouette, including within
    // curved faces where the body has no B-rep edge.
    candidates.extend(sides.chunk_by(|a, b| a.0 == b.0).filter_map(|group| {
        let (ends, first) = group[0];
        let opposite = group[1..].iter().find(|&&(_, index)| facing[first] != facing[index] && !sector_faces[triangles[index].face as usize]);
        (!sector_faces[triangles[first].face as usize]).then_some(opposite).flatten().map(|&(_, other)| Candidate {
            points: ends.map(|key| project(key.map(f64::from_bits).into())),
            incident_faces: [None; 2],
            silhouette_faces: [Some(triangles[first].face), Some(triangles[other].face)],
            meridian: false,
            edge: None,
        })
    }));
    candidates.retain(|edge| xy(edge.points[0]) != xy(edge.points[1]));

    let mut hidden = vec![Vec::new(); candidates.len()];
    clip_candidates(&candidates, &front, &sphere_group, chord, &mut hidden);
    let mut lines = Vec::new();
    let mut line_meta: Vec<(Option<TopoId>, [Option<Ix>; 2])> = Vec::new();
    let mut straight_edges = BTreeMap::new();
    let mut vertices = BTreeMap::new();
    let mut visible_edges = BTreeSet::new();
    let mut clipped_edges = vec![false; body.edges().len()];
    let mut visible_ends = vec![[false; 2]; body.edges().len()];
    let mut arcs = BTreeMap::new();
    let mut arc_tangencies = BTreeMap::new();
    let mut seen = BTreeSet::new();
    for (edge, intervals) in candidates.iter().zip(&mut hidden) {
        if let Some(index) = edge.edge
            && !intervals.is_empty()
        {
            clipped_edges[index as usize] = true;
        }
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
                    let edge_id = edge.edge.map(|index| body.edges()[index as usize].id);
                    let faces = if edge.edge.is_some() { edge.incident_faces } else { edge.silhouette_faces };
                    lines.push(points);
                    line_meta.push((edge_id, faces));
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
    let mut projected_circles = BTreeMap::new();
    let mut hole_faces = BTreeMap::new();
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
                    let mut loop_ids: Vec<_> = edges.clone().map(|index| body.edges()[index as usize].id).collect();
                    loop_ids.sort_unstable();
                    let mut derived = TopoId::derive("drawing.circle");
                    for &id in &loop_ids {
                        derived = derived.id(id);
                    }
                    let visible = loop_ids.iter().filter_map(|id| arcs.get(id)).flat_map(|arc| arc.visible.iter().copied()).collect();
                    let id = derived.finish();
                    let face = &body.faces()[body.loops()[loop_ix as usize].face as usize];
                    // A boss also has an inner loop at its foot. Only a concave wall bounds a bore.
                    if loop_ix != face.first_loop
                        && face.surface.plane().is_some_and(|plane| project(plane.normal).z > 0.0)
                        && body.loop_half_edges(loop_ix).all(|h| {
                            let half = &body.half_edges()[h as usize];
                            let twin = &body.half_edges()[half.twin as usize];
                            let wall = &body.faces()[body.loops()[twin.loop_ix as usize].face as usize];
                            !clipped_edges[half.edge as usize] && matches!(wall.surface, Surface::Cylinder(c) if !c.convex)
                        })
                    {
                        hole_faces.insert(id, face.id);
                    }
                    projected_circles.insert(id, ProjectedCircle { center, radius, visible });
                }
                circular_edges.extend(edges.map(|index| body.edges()[index as usize].id));
            }
        }
    }
    arcs.retain(|id, _| !circular_edges.contains(id));

    // GOST 2.307-2011, fig. 47: replace visible fillets <= 1 mm with sharp corner extensions.
    let mut small_fillets = BTreeSet::new();
    for (&arc_id, &sides) in &rounded_sides {
        let Some(arc) = arcs.get_mut(&arc_id) else { continue };
        if arc.radius > 1.0 {
            continue;
        }
        let [[a, b], [c, d]] = sides.map(|(_, pts)| pts);
        if b == d || parallel2d(a, b, c, d) {
            continue;
        }
        let t = orient2d_det(c, d, b) / (orient2d_det(c, d, a) - orient2d_det(c, d, b));
        let s = orient2d_det(a, b, d) / (orient2d_det(a, b, c) - orient2d_det(a, b, d));
        let corner = Vec2::new(b.x + (b.x - a.x) * t, b.y + (b.y - a.y) * t);
        if t > 0.0 && s > 0.0 && corner.x.is_finite() && corner.y.is_finite() {
            small_fillets.insert(arc_id);
            let replacements = [[b, corner], [d, corner]];
            arc.visible = replacements.to_vec();
            for segment in replacements {
                let mut key = segment.map(|p| [(p.x + 0.0).to_bits(), (p.y + 0.0).to_bits()]);
                key.sort_unstable();
                if key[0] != key[1] && seen.insert(key) {
                    lines.push(segment);
                    line_meta.push((None, [None; 2]));
                }
            }
        }
    }
    if !small_fillets.is_empty() {
        let mut kept_lines = Vec::with_capacity(lines.len());
        let mut kept_meta = Vec::with_capacity(line_meta.len());
        for (segment, meta) in lines.into_iter().zip(line_meta) {
            if meta.0.is_none_or(|id| !small_fillets.contains(&id)) {
                kept_lines.push(segment);
                kept_meta.push(meta);
            }
        }
        lines = kept_lines;
        line_meta = kept_meta;
    }

    let mut cylinders = BTreeMap::new();
    let tol = (4.0 * chord).max(0.1);
    struct CylinderPart {
        face_id: TopoId,
        axis_origin: Vec2,
        axis_dir: Vec2,
        radius: f64,
        t_min: f64,
        t_max: f64,
        visible_sides: [Vec<[Vec2; 2]>; 2],
    }
    type CylKey = (i64, i64, i64, i64);
    let mut cyl_groups: BTreeMap<CylKey, Vec<CylinderPart>> = BTreeMap::new();
    for (face_ix, face) in body.faces().iter().enumerate() {
        let Surface::Cylinder(cyl) = face.surface else { continue };
        let axis = project(cyl.axis);
        if axis.z != 0.0 {
            continue;
        }
        let axis_len = libm::hypot(axis.x, axis.y);
        if axis_len == 0.0 {
            continue;
        }
        let mut axis_dir = Vec2::new(axis.x / axis_len, axis.y / axis_len);
        if axis_dir.x < 0.0 || (axis_dir.x == 0.0 && axis_dir.y < 0.0) {
            axis_dir = Vec2::new(-axis_dir.x, -axis_dir.y);
        }
        let normal = Vec2::new(-axis_dir.y, axis_dir.x);
        let raw_origin = xy(project(cyl.origin));
        let perp = raw_origin.x * normal.x + raw_origin.y * normal.y;
        let axis_origin = Vec2::new(normal.x * perp, normal.y * perp);
        let mut visible_sides = [Vec::new(), Vec::new()];
        let mut t_min = f64::INFINITY;
        let mut t_max = f64::NEG_INFINITY;
        for (&[a, b], &(_, faces)) in lines.iter().zip(&line_meta) {
            if !faces.contains(&Some(face_ix as Ix)) {
                continue;
            }
            let d = Vec2::new(b.x - a.x, b.y - a.y);
            let len = libm::hypot(d.x, d.y);
            if len == 0.0 || (d.x * axis_dir.y - d.y * axis_dir.x).abs() / len > 1e-3 {
                continue;
            }
            let mid = Vec2::new((a.x + b.x) * 0.5, (a.y + b.y) * 0.5);
            let signed = (mid.x - axis_origin.x) * normal.x + (mid.y - axis_origin.y) * normal.y;
            if (signed.abs() - cyl.radius).abs() <= tol {
                for p in [a, b] {
                    let t = p.x * axis_dir.x + p.y * axis_dir.y;
                    t_min = t_min.min(t);
                    t_max = t_max.max(t);
                }
                visible_sides[usize::from(signed < 0.0)].push([a, b]);
            }
        }
        if !visible_sides[0].is_empty() || !visible_sides[1].is_empty() {
            let quant = |v: f64| (v * 1e6).round() as i64;
            let key = (quant(axis_dir.x), quant(axis_dir.y), quant(perp), quant(cyl.radius));
            cyl_groups.entry(key).or_default().push(CylinderPart {
                face_id: face.id,
                axis_origin,
                axis_dir,
                radius: cyl.radius,
                t_min,
                t_max,
                visible_sides,
            });
        }
    }
    for (_, mut parts) in cyl_groups {
        parts.sort_by(|a, b| a.t_min.total_cmp(&b.t_min).then(a.t_max.total_cmp(&b.t_max)).then(a.face_id.cmp(&b.face_id)));
        struct MergedCylinder {
            face_ids: Vec<TopoId>,
            axis_origin: Vec2,
            axis_dir: Vec2,
            radius: f64,
            t_max: f64,
            visible_sides: [Vec<[Vec2; 2]>; 2],
        }
        let mut merged: Vec<MergedCylinder> = Vec::new();
        for part in parts {
            if let Some(last) = merged.last_mut()
                && part.t_min <= last.t_max + tol
            {
                last.face_ids.push(part.face_id);
                last.t_max = last.t_max.max(part.t_max);
                for (target, src) in last.visible_sides.iter_mut().zip(part.visible_sides) {
                    for seg in src {
                        if !target.contains(&seg) {
                            target.push(seg);
                        }
                    }
                }
            } else {
                merged.push(MergedCylinder {
                    face_ids: vec![part.face_id],
                    axis_origin: part.axis_origin,
                    axis_dir: part.axis_dir,
                    radius: part.radius,
                    t_max: part.t_max,
                    visible_sides: part.visible_sides,
                });
            }
        }
        for MergedCylinder { mut face_ids, axis_origin, axis_dir, radius, visible_sides, .. } in merged {
            face_ids.sort_unstable();
            let mut derived = TopoId::derive("drawing.cylinder");
            for id in &face_ids {
                derived = derived.id(*id);
            }
            cylinders.insert(derived.finish(), ProjectedCylinder { axis_origin, axis_dir, radius, visible_sides });
        }
    }

    type SphereGroup = (Vec2, f64, Vec<TopoId>, Vec<[Vec2; 2]>);
    let mut spheres = BTreeSet::new();
    let mut sphere_groups: BTreeMap<([u64; 2], u64), SphereGroup> = BTreeMap::new();
    for (face_ix, face) in body.faces().iter().enumerate() {
        let Surface::Torus(t) = face.surface else { continue };
        if t.major != 0.0 || t.minor <= 0.0 {
            continue;
        }
        let center = xy(project(t.center));
        let key = ([(center.x + 0.0).to_bits(), (center.y + 0.0).to_bits()], (t.minor + 0.0).to_bits());
        let entry = sphere_groups.entry(key).or_insert_with(|| (center, t.minor, Vec::new(), Vec::new()));
        entry.2.push(face.id);
        for (&segment, &(_, faces)) in lines.iter().zip(&line_meta) {
            if faces.contains(&Some(face_ix as Ix)) {
                entry.3.push(segment);
            }
        }
    }
    for (_, (center, radius, mut face_ids, visible)) in sphere_groups {
        if visible.is_empty() {
            continue;
        }
        face_ids.sort_unstable();
        let mut derived = TopoId::derive("drawing.sphere");
        for id in &face_ids {
            derived = derived.id(*id);
        }
        let sphere_id = derived.finish();
        if !circles.iter().any(|&(c, r)| c == center && r == radius) {
            circles.push((center, radius));
        }
        projected_circles.insert(sphere_id, ProjectedCircle { center, radius, visible });
        spheres.insert(sphere_id);
    }

    OrthographicProjection {
        line_sources: line_meta.into_iter().map(|(edge, _)| edge).collect(),
        lines,
        straight_edges,
        vertices,
        arcs,
        arc_centers,
        arc_tangencies,
        rounded_sides,
        circles,
        projected_circles,
        hole_faces,
        cylinders,
        spheres,
    }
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

fn clip_candidates(candidates: &[Candidate], triangles: &[Triangle], sphere_group: &[Option<u32>], chord: f64, hidden: &mut [Vec<[f64; 2]>]) {
    let edges: Vec<_> = candidates.iter().map(|e| bounds(&e.points)).collect();
    let faces: Vec<_> = triangles.iter().map(|t| bounds(&t.points)).collect();
    let mut events: Vec<_> =
        edges.iter().enumerate().map(|(i, b)| (b.0.x, false, i)).chain(faces.iter().enumerate().map(|(i, b)| (b.0.x, true, i))).collect();
    events.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
    let mut active_edges: Vec<usize> = Vec::new();
    let mut active_faces: Vec<usize> = Vec::new();
    let mut clip = |e: usize, f: usize| {
        if overlap(edges[e], faces[f])
            && let Some(interval) = hidden_interval(&candidates[e], &triangles[f], sphere_group, chord)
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

fn hidden_interval(edge: &Candidate, triangle: &Triangle, sphere_group: &[Option<u32>], chord: f64) -> Option<[f64; 2]> {
    let [a, b, c] = triangle.points;
    let incident = edge.incident_faces.contains(&Some(triangle.face))
        || (edge.meridian
            && edge.incident_faces[0]
                .is_some_and(|f| sphere_group[f as usize].is_some() && sphere_group[f as usize] == sphere_group[triangle.face as usize]));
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
    fn only_the_inner_circle_of_a_washer_is_a_hole_on_the_visible_cap() {
        use crate::{ProfileArc, ProfileLoop, Region, extrude};
        let circle = |tag, radius| {
            let id = |k| TopoId::derive(tag).index(k).finish();
            ProfileLoop {
                points: [(1., 0.), (0., 1.), (-1., 0.), (0., -1.)].map(|(x, y)| Vec2::new(x * radius, y * radius)).to_vec(),
                vertices: (0..4).map(|k| [id(k), id(k + 4)]).collect(),
                sides: (8..12).map(id).collect(),
                arcs: vec![Some(ProfileArc { center: Vec2::default(), ccw: true }); 4],
            }
        };
        let caps = ["bottom", "top"].map(|tag| TopoId::derive(tag).finish());
        let region = Region { outer: circle("outer", 8.), holes: vec![circle("inner", 2.)], caps };
        let body = extrude(&[region], 0., 1.).unwrap();
        let [front, top, left] = orthographic_projections(&body).unwrap();
        assert!(front.hole_faces.is_empty() && left.hole_faces.is_empty());
        assert_eq!(top.lines.len(), top.line_sources.len());
        // Dimension circles merge quarters, but picking keeps the eight original edges.
        let sources: BTreeSet<_> = top
            .projected_circles
            .values()
            .flat_map(|circle| &circle.visible)
            .map(|segment| {
                let index = top.lines.iter().position(|line| line == segment).unwrap();
                top.line_sources[index].unwrap()
            })
            .collect();
        let upper: BTreeSet<_> =
            body.edges().iter().filter(|edge| body.edge_arc(edge).is_some_and(|arc| arc.center.z == 1.)).map(|edge| edge.id).collect();
        assert_eq!(sources, upper);
        assert_eq!(sources.len(), 8);
        assert_eq!(top.hole_faces.len(), 1);
        let (rim, face) = top.hole_faces.first_key_value().unwrap();
        assert_eq!(*face, caps[1]);
        assert_eq!(top.projected_circles[rim].radius, 2.);
        let reverse = projections_in_frames(&body, &[STANDARD_FRAMES[4]]).unwrap();
        assert_eq!(reverse[0].hole_faces.values().copied().collect::<Vec<_>>(), [caps[0]]);
    }

    #[test]
    fn an_inclined_view_exposes_the_near_corner_and_hides_the_far_one() {
        let body = crate::cuboid(TopoId::derive("box").finish(), Vec3::ZERO, Vec3::new(5., 5., 2.)).unwrap();
        let frame = [Vec3::new(0.6, 0.8, 0.), Vec3::new(0., 0., 1.), Vec3::new(0.8, -0.6, 0.)];
        let views = projections_in_frames(&body, &[frame, STANDARD_FRAMES[0], frame]).unwrap();
        let corner = |x, y| body.vertices().iter().find(|v| v.point == Vec3::new(x, y, 2.)).unwrap().id;
        assert_eq!(views[0].vertices[&corner(5., 0.)], Vec2::new(3., 2.));
        assert!(!views[0].vertices.contains_key(&corner(0., 5.)));
        assert_eq!(views[1].vertices[&corner(5., 0.)], Vec2::new(5., 2.));
        assert_eq!(views[0].lines, views[2].lines);
        assert_eq!(views[0].line_sources, views[2].line_sources);
        for (line, source) in views[0].lines.iter().zip(&views[0].line_sources) {
            assert!(views[0].straight_edges[&source.unwrap()].visible.contains(line));
        }
    }

    #[test]
    fn clips_only_the_middle_of_a_line_behind_a_face() {
        let points = [Vec3::new(-2.0, 0.0, 0.0), Vec3::new(2.0, 0.0, 0.0)];
        let edge = Candidate { points, incident_faces: [None; 2], silhouette_faces: [None; 2], meridian: false, edge: None };
        let face = Triangle { points: [Vec3::new(-1.0, -1.0, 1.0), Vec3::new(1.0, -1.0, 1.0), Vec3::new(0.0, 1.0, 1.0)], face: 0, curved: false };
        assert_eq!(hidden_interval(&edge, &face, &[], 0.0), Some([0.375, 0.625]));
        let nearer = Candidate { points: points.map(|p| Vec3::new(p.x, p.y, 2.0)), ..edge };
        assert_eq!(hidden_interval(&nearer, &face, &[], 0.0), None);
    }

    #[test]
    fn an_incident_rim_uses_the_mesh_chord_without_ignoring_nearer_surfaces() {
        let points = [Vec3::new(-2.0, 0.0, 0.0), Vec3::new(2.0, 0.0, 0.0)];
        let edge = Candidate { points, incident_faces: [Some(0), None], silhouette_faces: [None; 2], meridian: false, edge: None };
        let mut face =
            Triangle { points: [Vec3::new(-1.0, -1.0, 0.25), Vec3::new(1.0, -1.0, 0.25), Vec3::new(0.0, 1.0, 0.25)], face: 0, curved: true };
        assert_eq!(hidden_interval(&edge, &face, &[], 0.5), None);
        face.face = 1;
        assert_eq!(hidden_interval(&edge, &face, &[], 0.5), Some([0.375, 0.625]));
    }
}
