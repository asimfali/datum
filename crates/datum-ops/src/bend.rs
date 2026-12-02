//! The blank for a bend along a line of a sketch on a flat face (D312).
//!
//! The line of the sketch is an infinite axis. The material of the face, seen in the sketch's
//! coordinates, meets it in strips: each connected component of the axis over the material,
//! extended to the component's ends. A strip is bent whole, and only the strips that the sketch's
//! own segment reaches over a length of its own are bent: a segment ending on the edge of a cut
//! does not reach the strip beyond it. The area of the material on each side of the line tells
//! which side the caller bends by default.
//!
//! Which side of the line a point is on, and whether a point is material, are exact predicates;
//! where the axis meets an arc comes from the equation of the line and the circle. Areas are
//! `f64`, chords and circular segments summed in a fixed order, as [`ProfileLoop::area`] does.

mod form;
pub(crate) use form::form;

use datum_brep::{Body, BrepError, Ix, ProfileArc, ProfileLoop, Surface, TopoId};
use datum_math::{Carrier, Sign, Vec2, Vec3, crossings, inside_circle, orient2d};

use crate::cut::{Frame, outline};
use crate::sketch::Placed;

/// One strip of the bend line: a connected component of the infinite line through the sketch's
/// segment over the face's material, extended to the component's ends (sketch coordinates,
/// ordered along the line's direction).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BendStrip {
    pub ends: [Vec2; 2],
}

/// The strips of a bend line and the areas of the material on either side of it.
#[derive(Clone, Debug, PartialEq)]
pub struct BendStrips {
    pub strips: Vec<BendStrip>,
    /// Area of the material on the left / right of the line's direction.
    pub sides: [f64; 2],
}

/// Stage 1 of the bend by a sketch line (D312): the 2D half, the strips the sketch's segment
/// reaches and the areas of the material on each side of the line.
pub fn bend_strips(body: &Body, sketch: &Placed, line: &str) -> Result<BendStrips, BrepError> {
    let (loops, axis) = bend_outline(body, sketch, line)?;
    let runs = selected_runs(&loops, &axis)?;
    Ok(BendStrips { strips: runs.iter().map(|r| BendStrip { ends: r.ends.map(|s| s.point) }).collect(), sides: material_sides(&loops, &axis) })
}

/// A connected panel of the flat face after inserting the selected bend lines.
#[derive(Clone, Debug)]
pub struct BendPanel {
    pub outer: ProfileLoop,
    pub holes: Vec<ProfileLoop>,
    /// For each edge of the outer loop, the index in the selected strips if it is a bend.
    pub seams: Vec<Option<usize>>,
    /// Whether the panel lies on the left at its bend lines, looking along the sketch line.
    pub left: bool,
    // Source outline edges in outer-loop then hole order, one per profile edge.
    rim: Vec<Vec<Option<[usize; 2]>>>,
}

/// Partition the face along the bend strips reached by the sketch segment.
///
/// A strip must separate panels that can move relative to one another. A single strip from the
/// outside to a closed hole opens the hole into the boundary but leaves the panel connected.
pub fn bend_panels(body: &Body, sketch: &Placed, line: &str) -> Result<Vec<BendPanel>, BrepError> {
    let (loops, axis) = bend_outline(body, sketch, line)?;
    let runs = selected_runs(&loops, &axis)?;
    partition(&loops, &runs, None)
}

/// The tangency lines divide the blank into fixed panels, material to roll, and moving panels.
#[derive(Debug)]
pub struct BendBlank {
    pub fixed: Vec<BendPanel>,
    /// Each band has two seam edges carrying the same strip index.
    pub bands: Vec<BendPanel>,
    pub moving: Vec<BendPanel>,
    /// Neutral-layer distance between the two tangency lines.
    pub allowance: f64,
}

/// Physical settings for a bend. An unspecified side uses the smaller area, left in a tie.
#[derive(Clone, Copy, Debug)]
pub struct BendDims {
    pub left: Option<bool>,
    /// Bend angle in degrees.
    pub angle: f64,
    /// Inner bend radius.
    pub radius: f64,
    pub thickness: f64,
    pub k_factor: f64,
}

/// Lay out the material that will form the cylindrical bends, centered on the tool strike line.
pub fn bend_blank(body: &Body, sketch: &Placed, line: &str, dims: BendDims) -> Result<BendBlank, BrepError> {
    let BendDims { left, angle, radius, thickness, k_factor } = dims;
    let (loops, axis) = bend_outline(body, sketch, line)?;
    let selected = selected_runs(&loops, &axis)?;
    let left = left.unwrap_or_else(|| {
        let [left, right] = material_sides(&loops, &axis);
        left <= right
    });
    let err = |msg: &str| BrepError::Degenerate(format!("bend: {msg}"));
    if !(angle > 0.0 && angle <= 180.0 && radius > 0.0 && radius.is_finite() && thickness > 0.0 && thickness.is_finite())
        || !(0.0..=1.0).contains(&k_factor)
    {
        return Err(err("expected an angle greater than 0 and at most 180 degrees, positive radius and thickness, and a K-factor in [0, 1]"));
    }
    let radius = crate::sheet::bend_radius(angle, radius, thickness);
    let outer = radius + thickness;
    let allowance = angle.to_radians() * crate::unfold::neutral(radius, outer, k_factor);
    if !(outer > radius && allowance > 0.0 && allowance.is_finite()) {
        return Err(err("the bend radii or allowance cannot be represented"));
    }
    let half = if left { allowance * 0.5 } else { -allowance * 0.5 };
    let parallel = |offset| {
        Axis::new(unflat(&axis, Vec2::new(0.0, offset)), unflat(&axis, Vec2::new(axis.at(axis.b), offset)))
            .filter(|line| axis.side(line.a) == if offset > 0.0 { Sign::Positive } else { Sign::Negative })
            .ok_or_else(|| err("the bend allowance cannot be represented on this face"))
    };
    let entry = parallel(-half)?;
    let parallel = parallel(half)?;
    let entries = runs(&loops, &entry)?;
    let center = runs(&loops, &axis)?;
    let mut entry_runs = Vec::with_capacity(selected.len());
    for run in &selected {
        let overlaps = |a: &Run, b: &Run| {
            let [lo, hi] = a.ends.map(|s| axis.at(s.point));
            let [start, end] = b.ends.map(|s| axis.at(s.point));
            lo.max(start) < hi.min(end)
        };
        let mut matches = entries.iter().filter(|e| overlaps(run, e));
        let candidate = matches.next().ok_or_else(|| err("the first tangency does not reach the selected strip"))?;
        if matches.next().is_some() || center.iter().filter(|r| overlaps(r, candidate)).count() != 1 {
            return Err(err("the first tangency does not match a single selected strip"));
        }
        entry_runs.push(*candidate);
    }
    let selected = entry_runs;

    let mut blank = BendBlank { fixed: Vec::new(), bands: Vec::new(), moving: Vec::new(), allowance };
    for panel in partition(&loops, &selected, None)? {
        if panel.left != left {
            blank.fixed.push(panel);
            continue;
        }
        let mut first: Vec<_> = panel.seams.iter().flatten().copied().collect();
        first.sort_unstable();
        let mut region = vec![panel.outer];
        region.extend(panel.holes);
        let exits = runs(&region, &parallel)?;
        if exits.len() != first.len() {
            return Err(err("the second tangency does not reach every selected strip"));
        }
        let mut joined = Vec::new();
        let moving_start = blank.moving.len();
        for mut part in partition(&region, &exits, Some(&panel.rim))? {
            if part.left == left {
                blank.moving.push(part);
                continue;
            }
            // Each band joins one entry to one exit. Record the original strip on both seams so
            // assembly can match the fixed and moving panels without comparing world positions.
            let n = part.outer.points.len();
            let entry: Vec<_> = (0..n)
                .filter_map(|i| {
                    let p = part.outer.points[i];
                    let q = part.outer.points[(i + 1) % n];
                    first
                        .iter()
                        .copied()
                        .find(|&j| {
                            let [a, b] = selected[j].ends.map(|s| s.point);
                            [p, q] == [a, b] || [q, p] == [a, b]
                        })
                        .map(|j| (i, j))
                })
                .collect();
            let [(at, strip)] = entry[..] else {
                return Err(err("a bend band must join one entry tangency to one exit tangency"));
            };
            let mut seams = part.seams.iter_mut().flatten();
            let Some(exit) = seams.next() else {
                return Err(err("a bend band has no exit tangency"));
            };
            if seams.next().is_some() {
                return Err(err("a bend band has more than one exit tangency"));
            }
            joined.push((*exit, strip));
            *exit = strip;
            part.seams[at] = Some(strip);
            blank.bands.push(part);
        }
        joined.sort_unstable();
        let mut entries: Vec<_> = joined.iter().map(|&(_, entry)| entry).collect();
        entries.sort_unstable();
        if entries != first {
            return Err(err("the bend bands do not match the selected strips"));
        }
        for part in &mut blank.moving[moving_start..] {
            for seam in part.seams.iter_mut().flatten() {
                let j = joined.binary_search_by_key(seam, |&(exit, _)| exit).map_err(|_| err("an exit tangency has no bend band"))?;
                *seam = joined[j].1;
            }
        }
    }
    Ok(blank)
}

/// A side wall's correspondence between the original front and back boundary edges.
#[derive(Clone, Copy, Debug)]
pub struct BendRim {
    pub wall: TopoId,
    pub edges: [TopoId; 2],
    /// Original endpoint IDs, in front-boundary direction on both layers.
    pub vertices: [[TopoId; 2]; 2],
}

/// A partition of a flat sheet stock, linked to the original front, back and wall topology.
#[derive(Debug)]
pub struct BendImprint {
    pub blank: BendBlank,
    pub faces: [TopoId; 2],
    frame: [Vec3; 4],
    thickness: f64,
    rims: Vec<Vec<BendRim>>,
}

impl BendImprint {
    /// Lift a blank point to the two tangency locations on the original sheet.
    pub fn layers(&self, p: Vec2) -> [Vec3; 2] {
        let [o, x, y, z] = self.frame;
        let front = o + x * p.x + y * p.y;
        [front, front - z * self.thickness]
    }

    /// Which original wall a partition boundary edge belongs to. A tangency lies inside the
    /// blank and has no original wall. Loop zero is the outer loop.
    pub fn rim(&self, panel: &BendPanel, ring: usize, edge: usize) -> Option<&BendRim> {
        let [r, e] = (*panel.rim.get(ring)?.get(edge)?)?;
        self.rims.get(r)?.get(e)
    }
}

/// Imprint the blank on flat stock with a uniform thickness and matching front and back rims.
pub fn bend_imprint(body: &Body, sketch: &Placed, line: &str, dims: BendDims) -> Result<BendImprint, BrepError> {
    let blank = bend_blank(body, sketch, line, dims)?;
    let face = sketch.face.ok_or_else(|| BrepError::Unsupported("bend: the sketch must be on the sheet".into()))?;
    let front =
        body.faces().binary_search_by_key(&face, |f| f.id).map_err(|_| BrepError::LostReference(format!("bend: face {face:?} is not in the body")))?
            as Ix;
    let invalid = || BrepError::Unsupported("bend: expected flat sheet stock with corresponding front and back rims".into());
    let half = |h: Ix| body.half_edges()[h as usize];
    let face_at = |h: Ix| body.loops()[half(h).loop_ix as usize].face;
    let vert = |h: Ix| &body.vertices()[half(h).origin as usize];
    let edge = |h: Ix| body.edges()[half(h).edge as usize].id;
    let mut back = None;
    let mut walls = std::collections::BTreeSet::new();
    let shift = sketch.frame[3] * dims.thickness;
    let paired = |a: Vec3, b: Vec3| {
        let delta = a - b - shift;
        let size = a.to_array().into_iter().chain(b.to_array()).fold(dims.thickness, |size, n| size.max(n.abs()));
        delta.to_array().into_iter().all(|n| crate::sketch::within_rounding(n, size))
    };
    let mut rims = Vec::new();
    for l in body.face_loops(front) {
        let mut ring = Vec::new();
        for h in body.loop_half_edges(l) {
            let side = half(h).twin;
            let wall = face_at(side);
            let w = &body.faces()[wall as usize];
            match w.surface {
                Surface::Plane(_) => {}
                Surface::Cylinder(c) if crate::sketch::nearly_parallel(c.axis, sketch.frame[3]) => {}
                _ => return Err(invalid()),
            }
            if w.loop_count != 1 || body.loops()[half(side).loop_ix as usize].len != 4 || !walls.insert(wall) {
                return Err(invalid());
            }
            let opposite = half(body.next(body.next(side))).twin;
            let f = face_at(opposite);
            if f == front || back.is_some_and(|b| b != f) {
                return Err(invalid());
            }
            let Some(plane) = body.faces()[f as usize].surface.plane() else { return Err(invalid()) };
            if plane.normal.dot(sketch.frame[3]) >= 0.0 {
                return Err(invalid());
            }
            let a = [vert(h), vert(body.next(h))];
            let b = [vert(body.next(opposite)), vert(opposite)];
            if !(paired(a[0].point, b[0].point) && paired(a[1].point, b[1].point)) {
                return Err(invalid());
            }
            back = Some(f);
            ring.push(BendRim { wall: w.id, edges: [edge(h), edge(opposite)], vertices: [a.map(|v| v.id), b.map(|v| v.id)] });
        }
        rims.push(ring);
    }
    let back = back.ok_or_else(invalid)?;
    let back_count: usize = body.face_loops(back).map(|l| body.loop_half_edges(l).len()).sum();
    if back_count != walls.len() || body.faces().len() != walls.len() + 2 {
        return Err(invalid());
    }
    Ok(BendImprint { blank, faces: [face, body.faces()[back as usize].id], frame: sketch.frame, thickness: dims.thickness, rims })
}

#[derive(Clone, Copy)]
struct Boundary {
    point: Vec2,
    arc: Option<ProfileArc>,
    next: usize,
    end: Option<usize>,
    rim: Option<[usize; 2]>,
}

fn partition(loops: &[ProfileLoop], runs: &[Run], rims: Option<&[Vec<Option<[usize; 2]>>]>) -> Result<Vec<BendPanel>, BrepError> {
    let blocked = || BrepError::Degenerate("bend: selected strips do not separate fixed and moving panels".into());
    let mut stops: Vec<_> = runs.iter().flat_map(|r| r.ends).enumerate().collect();
    stops.sort_by(|(_, a), (_, b)| (a.ring, a.edge).cmp(&(b.ring, b.edge)).then(a.at.total_cmp(&b.at)));
    let mut stops = stops.into_iter().peekable();
    let mut endpoints = vec![0; 2 * runs.len()];
    let mut boundary = Vec::new();
    for (ring, l) in loops.iter().enumerate() {
        let start = boundary.len();
        for (edge, &point) in l.points.iter().enumerate() {
            let arc = l.arc(edge);
            let rim = rims.map_or(Some([ring, edge]), |rims| rims[ring][edge]);
            let mut push = |point, end| boundary.push(Boundary { point, arc, next: 0, end, rim });
            if !stops.peek().is_some_and(|(_, s)| (s.ring, s.edge, s.at) == (ring, edge, 0.0)) {
                push(point, None);
            }
            while let Some((end, stop)) = stops.next_if(|(_, s)| (s.ring, s.edge) == (ring, edge)) {
                push(stop.point, Some(end));
            }
        }
        let last = boundary.len() - 1;
        for (i, item) in boundary.iter_mut().enumerate().take(last + 1).skip(start) {
            item.next = if i == last { start } else { i + 1 };
            if let Some(end) = item.end {
                endpoints[end] = i;
            }
        }
    }

    let mut visited = vec![false; boundary.len()];
    let mut panels = Vec::new();
    let mut holes = Vec::new();
    for start in 0..boundary.len() {
        if visited[start] {
            continue;
        }
        let mut profile = ProfileLoop { points: Vec::new(), vertices: Vec::new(), sides: Vec::new(), arcs: Vec::new() };
        let mut seams = Vec::new();
        let mut rim = Vec::new();
        let mut left = None;
        let mut current = start;
        let mut push = |point, arc, seam, source| {
            profile.points.push(point);
            profile.arcs.push(arc);
            seams.push(seam);
            rim.push(source);
        };
        while !visited[current] {
            visited[current] = true;
            let item = boundary[current];
            push(item.point, item.arc, None, item.rim);
            current = item.next;
            if let Some(end) = boundary[current].end {
                // Interior lies to the left of an oriented boundary. At the end of a bend strip
                // the boundary continues across the strip, then resumes at its opposite end.
                let forward = end % 2 == 0;
                if left.is_some_and(|side| side != forward) {
                    return Err(blocked());
                }
                left = Some(forward);
                push(boundary[current].point, None, Some(end / 2), None);
                current = endpoints[end ^ 1];
            }
        }
        if profile.points.len() < 3 {
            return Err(blocked());
        }
        if profile.counterclockwise() {
            panels.push(BendPanel { outer: profile, holes: Vec::new(), seams, left: left.ok_or_else(blocked)?, rim: vec![rim] });
        } else if left.is_none() {
            holes.push((profile, rim));
        } else {
            return Err(blocked());
        }
    }
    for (hole, rim) in holes {
        let panel = panels.iter_mut().find(|p| p.outer.winding(hole.points[0]) != 0).ok_or_else(blocked)?;
        panel.holes.push(hole);
        panel.rim.push(rim);
    }
    Ok(panels)
}

fn bend_outline(body: &Body, sketch: &Placed, line: &str) -> Result<(Vec<ProfileLoop>, Axis), BrepError> {
    let unsupported = |m: &str| BrepError::Unsupported(format!("bend: {m}"));
    let id = sketch.face.ok_or_else(|| unsupported("a bend takes a sketch placed on a face of its body"))?;
    let f =
        body.faces().binary_search_by_key(&id, |f| f.id).map_err(|_| BrepError::LostReference(format!("bend: face {id:?} is not in the body")))?;
    // A sketch on a cylinder face carries its development, and its face is a cylinder: a sketch
    // with a plane frame lies on a plane face (`cut::from_face`), so the face decides.
    if !matches!(body.faces()[f].surface, Surface::Plane(_)) {
        return Err(unsupported("a bend takes a sketch on a plane face"));
    }
    let [o, x, y, z] = sketch.frame;
    // The face's material in the sketch's coordinates: its outline, the first loop outer and the
    // rest holes (D312).
    let loops = outline(body, f as Ix, &Frame::Plane { o, x, y, z })?;

    let l = sketch.lines.get(line).ok_or_else(|| BrepError::LostReference(format!("bend: no line `{line}` in the sketch")))?;
    let point = |n: &str| sketch.solved.points.get(n).copied().ok_or_else(|| BrepError::Sketch(format!("bend: no point `{n}` in the sketch")));
    let (a, b) = (point(&l.from)?, point(&l.to)?);
    let axis = Axis::new(a, b).ok_or_else(|| BrepError::Degenerate(format!("bend: the line `{line}` of the sketch has no length")))?;

    Ok((loops, axis))
}

fn selected_runs(loops: &[ProfileLoop], axis: &Axis) -> Result<Vec<Run>, BrepError> {
    let parts = runs(loops, axis)?;
    if parts.is_empty() {
        return Err(BrepError::Degenerate("bend: the line meets no material of the face".into()));
    }
    // The strip the segment reaches over a length of its own: a segment ending on an edge of a
    // cut touches the strip beyond it at a point, and does not bend it.
    let reach = axis.at(axis.b);
    let strips: Vec<Run> = parts.into_iter().filter(|r| r.ends[0].along.max(0.0) < r.ends[1].along.min(reach)).collect();
    if strips.is_empty() {
        return Err(BrepError::Degenerate("bend: the line of the sketch reaches no material of the face".into()));
    }
    Ok(strips)
}

/// The bend line in the sketch's coordinates: two points of the sketch's line, exactly, and the
/// unit direction from the first to the second.
struct Axis {
    a: Vec2,
    b: Vec2,
    along: Vec2,
}

impl Axis {
    fn new(a: Vec2, b: Vec2) -> Option<Self> {
        let d = Vec2::new(b.x - a.x, b.y - a.y);
        let len = libm::hypot(d.x, d.y);
        (len > 0.0).then(|| Self { a, b, along: Vec2::new(d.x / len, d.y / len) })
    }

    /// Where `p` lies along the line, from the segment's start.
    fn at(&self, p: Vec2) -> f64 {
        (p.x - self.a.x) * self.along.x + (p.y - self.a.y) * self.along.y
    }

    /// Which side of the line `p` is on, exactly: `Positive` left of the direction.
    fn side(&self, p: Vec2) -> Sign {
        orient2d(self.a, self.b, p)
    }
}

/// `p` in the line's coordinates: along the line from its start and to the left of it.
fn flat(axis: &Axis, p: Vec2) -> Vec2 {
    let d = Vec2::new(p.x - axis.a.x, p.y - axis.a.y);
    Vec2::new(d.x * axis.along.x + d.y * axis.along.y, -d.x * axis.along.y + d.y * axis.along.x)
}

/// The sketch's point at `p` of the line's coordinates.
fn unflat(axis: &Axis, p: Vec2) -> Vec2 {
    Vec2::new(axis.a.x + axis.along.x * p.x - axis.along.y * p.y, axis.a.y + axis.along.y * p.x + axis.along.x * p.y)
}

/// A strip of the line over the material, with its ends' places along the line.
#[derive(Clone, Copy)]
struct Run {
    ends: [Stop; 2],
}

/// The components of the line over the material of the face, in the line's direction.
///
/// Stops are the same point exactly when they are the same point (`Vec2` equality): the places one
/// crossing is found at cannot differ but by rounding. A window whose middle lies on an edge has no
/// length of its own there, where `ProfileLoop::winding` is not defined: it takes the material of
/// both its neighbours when both are material — a touch of the boundary, as a line tangent to a
/// hole, joins the strip — and none otherwise, ending the strip at the nearer stop. Nothing else
/// decides between a touch and a cut, and a hairline dip is no cut.
fn runs(loops: &[ProfileLoop], axis: &Axis) -> Result<Vec<Run>, BrepError> {
    let mut stops = Vec::new();
    for (ring, l) in loops.iter().enumerate() {
        stops.extend(loop_stops(l, ring, axis)?);
    }
    stops.sort_by(|a, b| a.along.total_cmp(&b.along));
    stops.dedup_by(|a, b| a.point == b.point);
    let mut states: Vec<State> = stops
        .windows(2)
        .map(|w| {
            let [a, b] = [w[0].point, w[1].point];
            let mid = Vec2::new(0.5 * (a.x + b.x), 0.5 * (a.y + b.y));
            if on_boundary(loops, mid) {
                State::OnEdge
            } else if material(loops, mid) {
                State::Inside
            } else {
                State::Outside
            }
        })
        .collect();
    // A window on the boundary is material only with material on both sides of it.
    for k in 0..states.len() {
        if states[k] != State::OnEdge {
            continue;
        }
        let before = states[..k].iter().rev().find(|s| **s != State::OnEdge);
        let after = states[k + 1..].iter().find(|s| **s != State::OnEdge);
        states[k] = if before == Some(&State::Inside) && after == Some(&State::Inside) { State::Inside } else { State::Outside };
    }
    let mut runs: Vec<Run> = Vec::new();
    let mut was_inside = false;
    for (k, w) in stops.windows(2).enumerate() {
        if states[k] == State::Outside {
            was_inside = false;
            continue;
        }
        match runs.last_mut() {
            Some(run) if was_inside => {
                run.ends[1] = w[1];
            }
            _ => runs.push(Run { ends: [w[0], w[1]] }),
        }
        was_inside = true;
    }
    Ok(runs)
}

/// Which side of its ends a window of the line lies on: material, none, or the boundary itself.
#[derive(Clone, Copy, PartialEq)]
enum State {
    Inside,
    Outside,
    /// A window with no length of its own: the middle lies on an edge of the face.
    OnEdge,
}

/// Whether `p`, a point of the line, lies on an edge of the face's loops: a contact is `Zero`.
fn on_boundary(loops: &[ProfileLoop], p: Vec2) -> bool {
    loops.iter().any(|l| {
        let n = l.points.len();
        l.points.iter().enumerate().any(|(k, &a)| {
            let b = l.points[(k + 1) % n];
            match l.arc(k) {
                None => orient2d(a, b, p) == Sign::Zero && p.x >= a.x.min(b.x) && p.x <= a.x.max(b.x) && p.y >= a.y.min(b.y) && p.y <= a.y.max(b.y),
                Some(arc) => {
                    let profile = ProfileArc { center: arc.center, ccw: arc.ccw };
                    p == a || p == b || (inside_circle(arc.center, a, p) == Sign::Zero && profile.turn(a, p).abs() <= profile.turn(a, b).abs())
                }
            }
        })
    })
}

/// Whether `p` lies in the material of the face: inside its first loop and outside the others.
fn material(loops: &[ProfileLoop], p: Vec2) -> bool {
    let Some((outer, holes)) = loops.split_first() else { return false };
    outer.winding(p) != 0 && holes.iter().all(|h| h.winding(p) == 0)
}

#[derive(Clone, Copy)]
struct Stop {
    point: Vec2,
    along: f64,
    ring: usize,
    edge: usize,
    /// Order along the boundary edge, zero at its start vertex.
    at: f64,
}

/// The places the line crosses the loop's boundary: inside an edge, and at a vertex with the
/// loop on both sides of the line there.
fn loop_stops(l: &ProfileLoop, ring: usize, axis: &Axis) -> Result<Vec<Stop>, BrepError> {
    let stop = |point, edge, at| Stop { point, along: axis.at(point), ring, edge, at };
    let n = l.points.len();
    let mut out = Vec::new();
    for (k, &p) in l.points.iter().enumerate() {
        let q = l.points[(k + 1) % n];
        match l.arc(k) {
            None => {
                let (sp, sq) = (axis.side(p), axis.side(q));
                if sp != Sign::Zero
                    && sq != Sign::Zero
                    && sp != sq
                    && let Some(&x) = crossings(Carrier::Line(axis.a, axis.b), Carrier::Line(p, q)).first()
                {
                    let at = libm::hypot(x.x - p.x, x.y - p.y);
                    out.push(stop(x, k, at));
                }
            }
            Some(arc) => {
                let r = libm::hypot(p.x - arc.center.x, p.y - arc.center.y);
                let profile = ProfileArc { center: arc.center, ccw: arc.ccw };
                let total = profile.turn(p, q).abs();
                for x in crossings(Carrier::Line(axis.a, axis.b), Carrier::Circle(arc.center, r)) {
                    // An end of the arc is a vertex of the loop: the pass below counts it.
                    if x == p || x == q {
                        continue;
                    }
                    let at = profile.turn(p, x).abs();
                    if at > 0.0 && at < total {
                        out.push(stop(x, k, at));
                    }
                }
            }
        }
    }
    for (k, &v) in l.points.iter().enumerate() {
        if axis.side(v) != Sign::Zero {
            continue;
        }
        let before = local_side(l, (k + n - 1) % n, axis, true)?;
        let after = local_side(l, k, axis, false)?;
        if before != Sign::Zero && after != Sign::Zero && before != after {
            out.push(stop(v, k, 0.0));
        }
    }
    Ok(out)
}

/// Which side of the line the loop's edge `k` lies on just next to its end (or its start): the
/// side of the edge's points nearest that vertex.
fn local_side(l: &ProfileLoop, k: usize, axis: &Axis, at_end: bool) -> Result<Sign, BrepError> {
    let n = l.points.len();
    let (p, q) = (l.points[k], l.points[(k + 1) % n]);
    match l.arc(k) {
        None => {
            let other = if at_end { p } else { q };
            match axis.side(other) {
                // Both ends on the line: the edge runs along it.
                Sign::Zero => Err(BrepError::Degenerate("bend: the line runs along an edge of the face".into())),
                s => Ok(s),
            }
        }
        Some(arc) => {
            let v = if at_end { q } else { p };
            let d = Vec2::new(v.x - arc.center.x, v.y - arc.center.y);
            let cos = d.x * axis.along.x + d.y * axis.along.y;
            // The edge leaves the line at the rate `ccw · cos φ`; just before its end it comes
            // from the other side. A line the circle only touches at the vertex leaves it at no
            // rate at all: the circle then lies wholly on its centre's side, at either end.
            match Sign::of(if arc.ccw { cos } else { -cos }) {
                Sign::Zero => match axis.side(arc.center) {
                    // A circle touching the line at a vertex whose centre is on the line too has
                    // no radius: a body the build refuses.
                    Sign::Zero => Err(BrepError::Degenerate("bend: an arc of the face has no side at a vertex on the line".into())),
                    s => Ok(s),
                },
                s if at_end => Ok(-s),
                s => Ok(s),
            }
        }
    }
}

/// The area of the material on the left and on the right of the line: the face's first loop
/// less its holes, each cut by the line into its two parts.
fn material_sides(loops: &[ProfileLoop], axis: &Axis) -> [f64; 2] {
    let mut sides = [0.0; 2];
    for (i, l) in loops.iter().enumerate() {
        let [left, right] = loop_sides(l, axis).map(f64::abs);
        let outer = if i == 0 { 1.0 } else { -1.0 };
        sides[0] += outer * left;
        sides[1] += outer * right;
    }
    sides
}

/// The signed areas of the parts of `l`'s region left and right of the line: chords and circular
/// segments, negative when the loop runs clockwise.
fn loop_sides(l: &ProfileLoop, axis: &Axis) -> [f64; 2] {
    let mut sides = [0.0; 2];
    let n = l.points.len();
    for (k, &p) in l.points.iter().enumerate() {
        let q = l.points[(k + 1) % n];
        match l.arc(k) {
            None => {
                let (sp, sq) = (axis.side(p), axis.side(q));
                if sp == Sign::Zero && sq == Sign::Zero {
                    continue;
                }
                if sp != Sign::Zero && sq != Sign::Zero && sp != sq {
                    if let Some(&x) = crossings(Carrier::Line(axis.a, axis.b), Carrier::Line(p, q)).first() {
                        add(&mut sides, straight(p, x, axis));
                        add(&mut sides, straight(x, q, axis));
                    }
                } else {
                    add(&mut sides, straight(p, q, axis));
                }
            }
            Some(arc) => {
                let profile = ProfileArc { center: arc.center, ccw: arc.ccw };
                let r = libm::hypot(p.x - arc.center.x, p.y - arc.center.y);
                let total = profile.turn(p, q).abs();
                let mut at = vec![0.0, total];
                for x in crossings(Carrier::Line(axis.a, axis.b), Carrier::Circle(arc.center, r)) {
                    if x == p || x == q {
                        continue;
                    }
                    let s = profile.turn(p, x).abs();
                    if s > 0.0 && s < total {
                        at.push(s);
                    }
                }
                at.sort_by(f64::total_cmp);
                at.dedup();
                let c = flat(axis, arc.center);
                let fp = flat(axis, p);
                let start = libm::atan2(fp.y - c.y, fp.x - c.x);
                let dir = if arc.ccw { 1.0 } else { -1.0 };
                let at_point = |s: f64| {
                    if s == 0.0 {
                        p
                    } else if s == total {
                        q
                    } else {
                        let (sn, cs) = libm::sincos(start + dir * s);
                        unflat(axis, Vec2::new(c.x + r * cs, c.y + r * sn))
                    }
                };
                for w in at.windows(2) {
                    if w[0] == w[1] {
                        continue;
                    }
                    add(&mut sides, curved(at_point(w[0]), at_point(w[1]), arc, axis));
                }
            }
        }
    }
    sides
}

/// The signed area under a straight piece and which side of the line it lies on.
fn straight(p: Vec2, q: Vec2, axis: &Axis) -> (Sign, f64) {
    let (fp, fq) = (flat(axis, p), flat(axis, q));
    let m = Vec2::new(0.5 * (p.x + q.x), 0.5 * (p.y + q.y));
    sided(axis.side(m), 0.5 * (fp.x * fq.y - fp.y * fq.x))
}

/// The signed area under a piece of the arc around `arc`'s centre from `p` to `q`, and which
/// side of the line it lies on.
fn curved(p: Vec2, q: Vec2, arc: ProfileArc, axis: &Axis) -> (Sign, f64) {
    let r = libm::hypot(p.x - arc.center.x, p.y - arc.center.y);
    let c = flat(axis, arc.center);
    let fp = flat(axis, p);
    let start = libm::atan2(fp.y - c.y, fp.x - c.x);
    let turn = ProfileArc { center: arc.center, ccw: arc.ccw }.turn(p, q);
    let (s1, c1) = libm::sincos(start);
    let (s2, c2) = libm::sincos(start + turn);
    let area = 0.5 * (r * c.x * (s2 - s1) - r * c.y * (c2 - c1) + r * r * turn);
    let (sm, cm) = libm::sincos(start + 0.5 * turn);
    let at = unflat(axis, Vec2::new(c.x + r * cm, c.y + r * sm));
    sided(axis.side(at), area)
}

/// A piece's area on the side it lies on. A piece on the line has no side and bounds no area:
/// only the hairline piece between two places of one crossing, rounded apart, is ever there.
fn sided(on: Sign, area: f64) -> (Sign, f64) {
    (on, if on == Sign::Zero { 0.0 } else { area })
}

/// Add a piece to the side it lies on.
fn add(sides: &mut [f64; 2], (on, area): (Sign, f64)) {
    match on {
        Sign::Positive => sides[0] += area,
        Sign::Negative => sides[1] += area,
        // On the line is no side, and such a piece bounds no area: only the hairline piece
        // between two places of one crossing, rounded apart, is ever there.
        Sign::Zero => debug_assert_eq!(area, 0.0, "a piece on the line has an area"),
    }
}
