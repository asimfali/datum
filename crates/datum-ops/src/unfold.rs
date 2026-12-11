//! The flat blank of sheet metal (M5d, M6; D69, D73): the outline and every cut of a sheet's
//! face laid flat, as the turret press cuts them before bending and rolling, and its DXF.
//!
//! Nothing is unrolled geometrically. The sheet is a tree of strips of plane and cylinder faces on
//! one side (D233), each going on smoothly from the one before across a bend line; each is laid by
//! a rigid map from where that line lies: a plane as it is, a cylinder by the length of its neutral
//! layer, at the K-factor of the thickness from the inside. Cuts keep their exact segments and arcs.
//! The blank is seen from the side of the face it is named by, Y along the bend lines of a chain or
//! up the face, X by the right hand, its corner at the origin. Parts of a blank may lie on one
//! another: it is still laid, and says where ([`Flat::overlaps`]).

use std::collections::{BTreeMap, BTreeSet};
use std::f64::consts::TAU;
use std::fmt::Write;
use std::ops::Range;

use datum_brep::{Body, BrepError, Curve, Cylinder, Ix, Surface, TopoId};
use datum_math::{Carrier, Sign, Vec2, Vec3, crossings, orient2d};

use crate::sketch::{find_face, opposite_cylinder};

/// The radius of the neutral layer of a bend between faces of radii `a` and `b`: `k` of the
/// thickness from the inside.
pub(crate) fn neutral(a: f64, b: f64, k: f64) -> f64 {
    a.min(b) + k * (a - b).abs()
}

/// The wall of the piece after the one with wall `w` along a curve of a cut's profile: a curve
/// across bend lines is cut into pieces, a circle's arcs follow one another (D197). The blank
/// joins such pieces back into the curve.
pub(crate) fn next_piece(w: TopoId) -> TopoId {
    TopoId::derive("cut.piece").id(w).finish()
}
/// A piece of a flat blank's outline or of a cut: arcs run counterclockwise from `start` to
/// `end` (radians); a hole cut by a circle is one. A polyline stands for a curve with no exact
/// DXF entity (a plane's cut through a rolled sheet, D211), within [`POLYLINE_DEVIATION`]: the
/// DXF holds it only when the engineer agrees (D147).
#[derive(Clone, Debug, PartialEq)]
pub enum FlatPiece {
    Line(Vec2, Vec2),
    Arc {
        center: Vec2,
        radius: f64,
        start: f64,
        end: f64,
    },
    Circle {
        center: Vec2,
        radius: f64,
    },
    /// Planar B-spline curve (e.g. quadratic/cubic Bezier from sketch text outlines).
    Spline {
        degree: u8,
        control_points: Vec<Vec2>,
        knots: Vec<f64>,
    },
    Polyline(Vec<Vec2>),
}

/// How far, in millimetres, a polyline of a blank strays from the curve it stands for: a
/// hundredth of what a laser cuts to.
pub const POLYLINE_DEVIATION: f64 = 1e-3;

impl FlatPiece {
    /// Circular extrema along the drawing axes, in left, right, bottom, top order.
    pub fn circular_extrema(&self) -> [Option<Vec2>; 4] {
        use std::f64::consts::{FRAC_PI_2, PI, TAU};

        match *self {
            Self::Arc { center, radius, start, end } => {
                let sweep = (end - start).rem_euclid(TAU);
                std::array::from_fn(|index| {
                    let angle = [PI, 0.0, -FRAC_PI_2, FRAC_PI_2][index];
                    let Vec2 { x, y } = Vec2::CARDINALS[index];
                    ((angle - start).rem_euclid(TAU) <= sweep).then(|| Vec2::new(center.x + x * radius, center.y + y * radius))
                })
            }
            Self::Circle { center, radius } => Vec2::CARDINALS.map(|Vec2 { x, y }| Some(Vec2::new(center.x + x * radius, center.y + y * radius))),
            _ => [None; 4],
        }
    }

    /// Sample a clamped Bezier `Spline` (degree 2 or 3) into points for preview/bounds.
    pub fn sample_spline(degree: u8, control_points: &[Vec2], steps: usize) -> Vec<Vec2> {
        if control_points.is_empty() {
            return Vec::new();
        }
        let n = steps.max(2);
        let mut pts = Vec::with_capacity(n + 1);
        match (degree, control_points) {
            (2, [p0, p1, p2]) => {
                for i in 0..=n {
                    let t = i as f64 / n as f64;
                    let u = 1.0 - t;
                    pts.push(Vec2::new(u * u * p0.x + 2.0 * u * t * p1.x + t * t * p2.x, u * u * p0.y + 2.0 * u * t * p1.y + t * t * p2.y));
                }
            }
            (3, [p0, p1, p2, p3]) => {
                for i in 0..=n {
                    let t = i as f64 / n as f64;
                    let u = 1.0 - t;
                    let (u2, t2) = (u * u, t * t);
                    pts.push(Vec2::new(
                        u2 * u * p0.x + 3.0 * u2 * t * p1.x + 3.0 * u * t2 * p2.x + t2 * t * p3.x,
                        u2 * u * p0.y + 3.0 * u2 * t * p1.y + 3.0 * u * t2 * p2.y + t2 * t * p3.y,
                    ));
                }
            }
            _ => pts.extend_from_slice(control_points),
        }
        pts
    }

    /// Endpoints and axis extrema of the piece, for the blank's bounding box.
    pub fn key_points(&self) -> Vec<Vec2> {
        let on = |c: Vec2, r: f64, x: f64, y: f64| Vec2::new(c.x + r * x, c.y + r * y);
        match *self {
            FlatPiece::Line(a, b) => vec![a, b],
            FlatPiece::Arc { center, radius, start, end } => {
                let at = |a| {
                    let (s, c) = libm::sincos(a);
                    on(center, radius, c, s)
                };
                let mut points = vec![at(start), at(end)];
                let [left, right, bottom, top] = self.circular_extrema();
                for point in [right, top, left, bottom].into_iter().flatten() {
                    points.push(point);
                }
                points
            }
            FlatPiece::Circle { center, radius } => {
                [(1.0, 0.0), (0.0, 1.0), (-1.0, 0.0), (0.0, -1.0)].map(|(x, y)| on(center, radius, x, y)).to_vec()
            }
            FlatPiece::Spline { ref control_points, .. } => control_points.clone(),
            FlatPiece::Polyline(ref pts) => pts.clone(),
        }
    }

    /// The same piece moved by `-lo`.
    pub(crate) fn shifted(&self, lo: Vec2) -> Self {
        let s = |p: Vec2| Vec2::new(p.x - lo.x, p.y - lo.y);
        match self {
            Self::Line(a, b) => Self::Line(s(*a), s(*b)),
            Self::Arc { center, radius, start, end } => Self::Arc { center: s(*center), radius: *radius, start: *start, end: *end },
            Self::Circle { center, radius } => Self::Circle { center: s(*center), radius: *radius },
            Self::Spline { degree, control_points, knots } => {
                Self::Spline { degree: *degree, control_points: control_points.iter().map(|&p| s(p)).collect(), knots: knots.clone() }
            }
            Self::Polyline(pts) => Self::Polyline(pts.iter().map(|&p| s(p)).collect()),
        }
    }
}

/// Bend direction as seen from the side developed onto the drawing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BendDirection {
    Up,
    Down,
}

impl BendDirection {
    pub(crate) fn from_inner_side(inner: bool) -> Self {
        if inner { Self::Up } else { Self::Down }
    }
}

/// A press-brake axis at the middle of the developed bend allowance.
#[derive(Clone, Debug, PartialEq)]
pub struct BendCenter {
    pub ends: [Vec2; 2],
    pub face: TopoId,
    pub direction: BendDirection,
}

/// A flat blank: the value of an unfold feature.
#[derive(Clone, Debug, PartialEq)]
pub struct Flat {
    pub pieces: Vec<FlatPiece>,
    /// Width (along X) and height of the blank.
    pub size: Vec2,
    /// The name of each piece, from where it comes (D222): the face of the body beside it (the
    /// wall of a cut, an end of the sheet); a curve of a cut across bend lines by a first piece of
    /// it ([`run_name`]), the same on either side.
    pub ids: Vec<TopoId>,
    /// The bend lines (both tangent lines of each bend): guides on the blank, not in its DXF.
    pub bends: Vec<[Vec2; 2]>,
    pub bend_centers: Vec<BendCenter>,
    /// The center guides of bends along a path, exported on the DXF's BEND layer.
    pub bend_curves: Vec<FlatPiece>,
    pub bend_curve_directions: Vec<BendDirection>,
    /// Stable references and exact endpoints of bend curves made from a path.
    pub(crate) bend_curve_refs: Vec<(TopoId, [Vec2; 2])>,
    /// The name of each bend line: from the two strips of the sheet it lies between, on the side
    /// the blank is seen from (the other side's are other faces).
    pub bend_ids: Vec<TopoId>,
    /// The pieces that are the blank's outer outline: one closed cycle, the rest of the outline
    /// (a cut across a bend line) lies inside it.
    pub outer: Range<usize>,
    /// The ends of each piece of the outer outline, the very vertices where it meets the next, so
    /// that pieces meeting there share a point: a line's as it runs, an arc's counterclockwise.
    pub ends: Vec<[Vec2; 2]>,
    /// The sketch frame (origin, X, Y, Z) on the plane of the face the blank is laid from, such
    /// that a point of the plane at sketch coordinates (X, Y) lies on the blank at (X, Y): a
    /// sketch with this frame lies on the blank (D222). Z is the face's outward normal, the side
    /// the blank is seen from. None for a rolled sheet or a cone.
    pub frame: Option<[Vec3; 4]>,
    /// The face the frame lies on, if there is one.
    pub home: Option<TopoId>,
    /// The K-factor it is laid at: what a sketch on it has to lay its bends at, or else its cuts
    /// across bends, made at this K, do not lie on the sketch's blank.
    pub k_factor: f64,
    /// Where the blank lies on itself, metal on metal, so it can't be cut in one piece until a corner
    /// is cut: a box about each such place. Not in the hash: it follows from the pieces.
    pub overlaps: Vec<[Vec2; 2]>,
    /// Of the outline pieces and bend center guides the DXF holds.
    pub hash: [u8; 32],
    /// How each wall lies, as `frame` does for the first: what finds a line of an earlier blank on
    /// this one, whichever face it is laid from now. Not in the hash: it follows from the laying.
    pub planes: Vec<[Vec3; 4]>,
    /// The original planar faces of this side and the wall frame that lays each of them.
    plane_faces: Vec<(TopoId, usize)>,
}

/// A cut along a line of a sketch on sheet metal (D235): its ends in space, on the plane of normal
/// `normal` the sketch lies on, and its width.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LineCut {
    pub ends: [Vec3; 2],
    pub normal: Vec3,
    pub kerf: f64,
    /// A curve of the chain that is an arc (D237): its centre, and whether it runs counterclockwise
    /// seen from the side `normal` points to.
    pub arc: Option<(Vec3, bool)>,
}

/// One stamp cut on the blank, in wall coordinates.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct StampCut {
    /// The placement face followed by its opposite face across the sheet.
    pub faces: [TopoId; 2],
    pub points: Vec<Vec3>,
    pub normal: Vec3,
    pub ids: Vec<TopoId>,
    pub arcs: Vec<Option<(Vec3, bool)>>,
}

/// The line a cut's gap closes to on the blank, as a length along it and a distance off it.
#[derive(Clone, Copy)]
enum Centre {
    Line { a: Vec2, b: Vec2, ux: f64, uy: f64, length: f64 },
    Arc { a: Vec2, b: Vec2, center: Vec2, radius: f64, ccw: bool, length: f64 },
}

impl Centre {
    fn new(a: Vec2, b: Vec2, arc: Option<(Vec2, bool)>) -> Option<Self> {
        if let Some((center, ccw)) = arc {
            let radius = libm::hypot(a.x - center.x, a.y - center.y);
            let turn = datum_brep::ProfileArc { center, ccw }.turn(a, b).abs();
            return (radius > 0.0).then_some(Self::Arc { a, b, center, radius, ccw, length: radius * turn });
        }
        let length = libm::hypot(b.x - a.x, b.y - a.y);
        (length > 0.0).then(|| Self::Line { a, b, ux: (b.x - a.x) / length, uy: (b.y - a.y) / length, length })
    }

    fn length(self) -> f64 {
        match self {
            Self::Line { length, .. } | Self::Arc { length, .. } => length,
        }
    }

    /// How far along it `p` lies, from its start; out of its range past its ends.
    fn along(self, p: Vec2) -> f64 {
        match self {
            Self::Line { a, ux, uy, .. } => (p.x - a.x) * ux + (p.y - a.y) * uy,
            Self::Arc { a, center, radius, ccw, length, .. } => {
                // From the middle, so that what lies past an end is not taken for the other end.
                let half = 0.5 * length / radius * if ccw { 1.0 } else { -1.0 };
                let (s, c) = libm::sincos(half);
                let (ax, ay) = (a.x - center.x, a.y - center.y);
                let (mx, my) = (ax * c - ay * s, ax * s + ay * c);
                let (px, py) = (p.x - center.x, p.y - center.y);
                let t = libm::atan2(mx * py - my * px, mx * px + my * py);
                0.5 * length + radius * if ccw { t } else { -t }
            }
        }
    }

    /// How far off it `p` lies, either way by sign.
    fn off(self, p: Vec2) -> f64 {
        match self {
            Self::Line { a, ux, uy, .. } => -(p.x - a.x) * uy + (p.y - a.y) * ux,
            Self::Arc { center, radius, .. } => libm::hypot(p.x - center.x, p.y - center.y) - radius,
        }
    }

    /// The point of it at length `t`: its very ends at its ends, where the next curve starts.
    fn at(self, t: f64) -> Vec2 {
        match self {
            Self::Line { a, .. } | Self::Arc { a, .. } if t <= 0.0 => a,
            Self::Line { b, length, .. } | Self::Arc { b, length, .. } if t >= length => b,
            Self::Line { a, ux, uy, .. } => Vec2::new(a.x + ux * t, a.y + uy * t),
            Self::Arc { a, center, radius, ccw, .. } => {
                let (s, c) = libm::sincos(t / radius * if ccw { 1.0 } else { -1.0 });
                let (ax, ay) = (a.x - center.x, a.y - center.y);
                Vec2::new(center.x + ax * c - ay * s, center.y + ax * s + ay * c)
            }
        }
    }

    /// Where the line from `far` to `was`, which ends in the cut, crosses it.
    fn crossing(self, far: Vec2, was: Vec2) -> Vec2 {
        match self {
            Self::Line { .. } => {
                let t = self.off(far) / (self.off(far) - self.off(was));
                Vec2::new(far.x + (was.x - far.x) * t, far.y + (was.y - far.y) * t)
            }
            Self::Arc { center, radius, .. } => {
                let (dx, dy, fx, fy) = (was.x - far.x, was.y - far.y, far.x - center.x, far.y - center.y);
                let (a, b, c) = (dx * dx + dy * dy, fx * dx + fy * dy, fx * fx + fy * fy - radius * radius);
                let root = (b * b - a * c).max(0.0).sqrt();
                // The root nearer the end that lies in the cut.
                let t = [(-b - root) / a, (-b + root) / a].into_iter().min_by(|p, q| (p - 1.0).abs().total_cmp(&(q - 1.0).abs())).unwrap_or(1.0);
                Vec2::new(far.x + dx * t, far.y + dy * t)
            }
        }
    }

    /// The piece of it from length `s` to `e`.
    fn piece(self, s: f64, e: f64) -> FlatPiece {
        match self {
            Self::Line { .. } => FlatPiece::Line(self.at(s), self.at(e)),
            Self::Arc { center, ccw, .. } => arc_piece(center, self.at(s), self.at(e), ccw),
        }
    }
}

/// How near a corner of a cut along a line has to be to its sides to be one, in mm: the blank's
/// pieces are laid through bends, some bits off the sketch's line (D235).
pub(crate) const ON_KERF: f64 = 1e-7;
/// How far past a line's end its cut may run where the end lies on an edge, in kerfs.
pub(crate) const KERF_PAST: f64 = 4.0;

impl Flat {
    /// Add each cut to its developed wall.
    pub(crate) fn with_stamp_cuts(mut self, cuts: &[StampCut]) -> Result<Self, BrepError> {
        for cut in cuts {
            let &(_, wall) = self
                .plane_faces
                .iter()
                .find(|(face, _)| cut.faces.contains(face))
                .ok_or_else(|| BrepError::Unsupported("unfold: the stamped wall does not lie on this blank".into()))?;
            let [origin, x, y, normal] = self.planes[wall];
            let project = |p: Vec3| Vec2::new((p - origin).dot(x), (p - origin).dot(y));
            let same_side = normal.dot(cut.normal) > 0.0;
            self.pieces.extend(cut.points.windows(2).zip(&cut.arcs).map(|(edge, arc)| {
                let (a, b) = (project(edge[0]), project(edge[1]));
                match arc {
                    Some((center, ccw)) => arc_piece(project(*center), a, b, *ccw == same_side),
                    None => FlatPiece::Line(a, b),
                }
            }));
            self.ids.extend(&cut.ids);
        }
        Ok(Self {
            k_factor: self.k_factor,
            overlaps: self.overlaps,
            planes: self.planes,
            plane_faces: self.plane_faces,
            bend_centers: self.bend_centers,
            bend_curve_directions: self.bend_curve_directions,
            bend_curve_refs: self.bend_curve_refs,
            ..Self::new(self.pieces, self.ids, self.size, self.bends, self.bend_ids, (self.outer, self.ends), self.home.zip(self.frame))
        }
        .with_bend_curves(self.bend_curves))
    }

    /// The blank with cuts along lines `lines` (ends in space, width; D235) as the laser cuts them:
    /// each one line, the gap the part shows closed. The sides and ends of each cut go; the edges
    /// running into them go on to the line; the line stands where metal met it. A curve running
    /// into a cut stays as it is.
    #[must_use]
    pub fn with_lines_closed(&self, lines: &[LineCut]) -> Self {
        if lines.is_empty() {
            return self.clone();
        }
        let (mut pieces, mut ids) = (self.pieces.clone(), self.ids.clone());
        let mut gone = vec![false; pieces.len()];
        let mut new: Vec<(FlatPiece, TopoId)> = Vec::new();
        // Each cut's line on the blank; none if it lies on no wall.
        let centres: Vec<Option<(Centre, f64)>> = lines
            .iter()
            .map(|&LineCut { ends: [from, to], normal, kerf, arc }| {
                // The wall the sketch's plane is, or the one across the sheet seen from the other side.
                let away = |f: &[Vec3; 4]| (from - f[0]).dot(f[3]).abs();
                let wall = self.planes.iter().filter(|f| crate::sketch::nearly_parallel(f[3], normal)).min_by(|p, q| away(p).total_cmp(&away(q)));
                let &[o, x, y, z] = wall?;
                let flat = |p: Vec3| Vec2::new((p - o).dot(x), (p - o).dot(y));
                let arc = arc.map(|(c, ccw)| (flat(c), ccw == (normal.dot(z) > 0.0)));
                Some((Centre::new(flat(from), flat(to), arc)?, kerf))
            })
            .collect();
        let on = |c: Centre, kerf: f64, p: Vec2| {
            let past = KERF_PAST * kerf + ON_KERF;
            c.off(p).abs() <= 0.5 * kerf + ON_KERF && c.along(p) >= -past && c.along(p) <= c.length() + past
        };
        // The sides and ends of the cuts, each with its own: a chain's next curve runs out of this
        // one's reach, and is no edge running into it.
        let mut side: Vec<Option<usize>> = vec![None; pieces.len()];
        for (l, (c, kerf)) in centres.iter().enumerate().filter_map(|(l, c)| Some((l, (*c)?))) {
            for (k, piece) in pieces.iter().enumerate() {
                let ends = match *piece {
                    FlatPiece::Line(p, q) => [p, q],
                    FlatPiece::Arc { center, radius, start, end } => match c {
                        // Only a wall of the cut itself: round the same centre.
                        Centre::Arc { center: m, .. } if libm::hypot(center.x - m.x, center.y - m.y) <= ON_KERF => {
                            let point = |t: f64| Vec2::new(center.x + radius * libm::cos(t), center.y + radius * libm::sin(t));
                            [point(start), point(end)]
                        }
                        _ => continue,
                    },
                    _ => continue,
                };
                if side[k].is_none() && on(c, kerf, ends[0]) && on(c, kerf, ends[1]) {
                    side[k] = Some(l);
                }
            }
        }
        // Edges running into a cut go on to its line, to where they cross it.
        let mut met: Vec<Vec<(Vec2, f64)>> = vec![Vec::new(); lines.len()];
        for (l, (c, kerf)) in centres.iter().enumerate().filter_map(|(l, c)| Some((l, (*c)?))) {
            for (k, piece) in pieces.iter_mut().enumerate() {
                if side[k].is_some() {
                    continue;
                }
                match piece {
                    FlatPiece::Line(p, q) => {
                        if on(c, kerf, *p) == on(c, kerf, *q) {
                            continue;
                        }
                        let (end, far) = if on(c, kerf, *p) { (&mut *p, *q) } else { (&mut *q, *p) };
                        let was = *end;
                        let crossing = c.crossing(far, was);
                        *end = crossing;
                        met[l].push((was, c.along(crossing)));
                    }
                    FlatPiece::Arc { center, radius, start, end } => {
                        let at_angle = |t: f64| Vec2::new(center.x + *radius * libm::cos(t), center.y + *radius * libm::sin(t));
                        let (p, q) = (at_angle(*start), at_angle(*end));
                        if on(c, kerf, p) == on(c, kerf, q) {
                            continue;
                        }
                        let (angle, was) = if on(c, kerf, p) { (start, p) } else { (end, q) };
                        let carrier = match c {
                            Centre::Line { a, b, .. } => Carrier::Line(a, b),
                            Centre::Arc { center: mc, radius: mr, .. } => Carrier::Circle(mc, mr),
                        };
                        let hits = crossings(carrier, Carrier::Circle(*center, *radius));
                        let Some(crossing) =
                            hits.into_iter().min_by(|a, b| libm::hypot(a.x - was.x, a.y - was.y).total_cmp(&libm::hypot(b.x - was.x, b.y - was.y)))
                        else {
                            continue;
                        };
                        *angle = libm::atan2(crossing.y - center.y, crossing.x - center.x);
                        met[l].push((was, c.along(crossing)));
                    }
                    _ => {}
                }
            }
        }
        // Where a side ended at an edge, the line ends where that edge does.
        for (l, (c, _)) in centres.iter().enumerate().filter_map(|(l, c)| Some((l, (*c)?))) {
            let length = c.length();
            let reach =
                |p: Vec2| met[l].iter().find(|(q, _)| (q.x - p.x).abs() <= ON_KERF && (q.y - p.y).abs() <= ON_KERF).map_or(c.along(p), |m| m.1);
            let mut spans: Vec<(f64, f64, TopoId)> = Vec::new();
            for k in (0..pieces.len()).filter(|&k| side[k] == Some(l)) {
                gone[k] = true;
                let [p, q] = match pieces[k] {
                    FlatPiece::Line(p, q) => [p, q],
                    FlatPiece::Arc { center, radius, start, end } => {
                        [start, end].map(|t| Vec2::new(center.x + radius * libm::cos(t), center.y + radius * libm::sin(t)))
                    }
                    _ => continue,
                };
                let (s, e) = (reach(p).clamp(0.0, length), reach(q).clamp(0.0, length));
                spans.push((s.min(e), s.max(e), ids[k]));
            }
            spans.sort_by(|p, q| p.0.total_cmp(&q.0).then(p.1.total_cmp(&q.1)));
            let mut run: Option<(f64, f64, TopoId)> = None;
            let line = |r: (f64, f64, TopoId)| (c.piece(r.0, r.1), TopoId::derive("flat.cut.line").id(r.2).finish());
            for (s, e, id) in spans {
                match &mut run {
                    Some(r) if s <= r.1 + ON_KERF => r.1 = r.1.max(e),
                    _ => {
                        new.extend(run.take().filter(|r| r.1 > r.0).map(line));
                        run = Some((s, e, id));
                    }
                }
            }
            new.extend(run.filter(|r| r.1 > r.0).map(line));
        }
        let outer = self.outer.clone();
        let kept = |k: &usize| !gone[*k];
        let ends: Vec<[Vec2; 2]> = outer.clone().filter(kept).filter_map(|k| self.ends.get(k - outer.start).copied()).collect();
        let before = (0..outer.start).filter(kept).count();
        let range = before..before + ends.len();
        let mut keep = gone.iter().map(|g| !g);
        pieces.retain(|_| keep.next().unwrap_or(true));
        let mut keep = gone.iter().map(|g| !g);
        ids.retain(|_| keep.next().unwrap_or(true));
        for (p, id) in new {
            pieces.push(p);
            ids.push(id);
        }
        let home = self.home.zip(self.frame);
        Self {
            k_factor: self.k_factor,
            overlaps: self.overlaps.clone(),
            planes: self.planes.clone(),
            plane_faces: self.plane_faces.clone(),
            bend_centers: self.bend_centers.clone(),
            bend_curve_directions: self.bend_curve_directions.clone(),
            bend_curve_refs: self.bend_curve_refs.clone(),
            ..Self::new(pieces, ids, self.size, self.bends.clone(), self.bend_ids.clone(), (range, ends), home)
        }
        .with_bend_curves(self.bend_curves.clone())
    }
}

/// A strip of the sheet in the tree the blank is laid by (D233).
pub(crate) struct Node {
    pub(crate) faces: Vec<Ix>,
    /// The strip it is laid from, and the half-edge of that strip's on the bend line between them.
    pub(crate) parent: Option<(usize, Ix)>,
}

/// How a strip lies on the blank: a rigid map, whatever way it turned from the strip before it.
#[derive(Clone, Copy)]
pub(crate) enum Lay {
    /// A plane: `start` lies at `o`, and `ex` and `ey`, its unit directions, along the blank's X and Y.
    Plane { o: Vec2, start: Vec3, ex: Vec3, ey: Vec3 },
    /// A cylinder: `line`, a point of the bend line it starts from, lies at `o`; the length along
    /// its neutral layer goes along `u` on the blank, the length along the unit `d` along `v`.
    /// `origin` is a point of its axis, `axis` the unit axis it turns about along the sheet, `start`
    /// the unit direction across the axis where it starts, `span` its angle, `neutral` the radius
    /// of its neutral layer.
    Bend { o: Vec2, line: Vec3, d: Vec3, u: Vec2, v: Vec2, origin: Vec3, axis: Vec3, start: Vec3, span: f64, neutral: f64 },
}

impl Lay {
    /// A planar wall's frame, with its origin at the blank's corner.
    fn frame(self, lo: Vec2) -> Option<[Vec3; 4]> {
        let Self::Plane { o, start, ex, ey } = self else { return None };
        Some([start + ex * (lo.x - o.x) + ey * (lo.y - o.y), ex, ey, ex.cross(ey)])
    }

    /// Where `p`, a point of the strip (or of its neutral layer), lies on the blank.
    fn at(&self, p: Vec3) -> Vec2 {
        match *self {
            Self::Plane { o, start, ex, ey } => Vec2::new(o.x + (p - start).dot(ex), o.y + (p - start).dot(ey)),
            Self::Bend { o, line, d, u, v, origin, axis, start, span, neutral } => {
                let w = p - origin;
                let across = w - axis * w.dot(axis);
                let mut theta = libm::atan2(axis.dot(start.cross(across)), start.dot(across));
                // The turn about the axis is cut opposite the middle of the face.
                if theta < 0.5 * span - std::f64::consts::PI {
                    theta += TAU;
                }
                let (a, b) = (neutral * theta, (p - line).dot(d));
                Vec2::new(o.x + u.x * a + v.x * b, o.y + u.y * a + v.y * b)
            }
        }
    }
}

/// The faces that go on smoothly from `x` across an edge of its outline, each once with the first
/// half-edge it is across (a cut across the bend line breaks it into several): outward normals
/// agree along the edge (a bend line), where an end or a cap of the sheet turns by a right angle.
/// Two planes never meet at a bend line (a bend is a cylinder): walls of a mitred corner (D229)
/// meet at 45°, no less apart than a bend line's sides by the normals alone.
pub(crate) fn smooth(body: &Body, x: Ix) -> Vec<(Ix, Ix)> {
    let mut seen = BTreeSet::new();
    let he = |h: Ix| body.half_edges()[h as usize];
    let face_of = |h: Ix| body.loops()[he(h).loop_ix as usize].face;
    let normal = |x: Ix, p: Vec3| body.faces()[x as usize].surface.normal_at(p);
    body.face_loops(x)
        .flat_map(|l| body.loop_half_edges(l))
        .filter_map(|h| {
            let y = face_of(he(h).twin);
            // At a vertex, on both surfaces: the chord of a half circle (a round relief's edge)
            // has its middle on the cylinder's axis, where the normal is rounding alone.
            let m = body.point(he(h).origin);
            let planes = [x, y].iter().all(|&f| matches!(body.faces()[f as usize].surface, Surface::Plane(_)));
            (y != x && !planes && normal(x, m).dot(normal(y, m)) > 0.5).then_some((y, h))
        })
        .filter(|&(y, _)| seen.insert(y))
        .collect()
}

/// The strip of face `x`: the faces of its surface. One face, or the pieces a cut divided it
/// into (D201): they keep its surface bit for bit, so they are found by it, not by nearness.
/// In face order.
pub(crate) fn strip(body: &Body, x: Ix) -> Vec<Ix> {
    let surface = body.faces()[x as usize].surface;
    (0..body.faces().len() as Ix).filter(|&y| body.faces()[y as usize].surface == surface).collect()
}

/// The strips of the sheet that go on smoothly from strip `s`, each once, its own faces left out.
fn beside(body: &Body, s: &[Ix], skip: &BTreeSet<Ix>) -> Vec<Vec<Ix>> {
    let mut out: Vec<Vec<Ix>> = Vec::new();
    for &x in s {
        for (y, _) in smooth(body, x) {
            if !s.contains(&y) && !skip.contains(&y) && !out.iter().any(|t| t.contains(&y)) {
                out.push(strip(body, y));
            }
        }
    }
    out
}

/// The bends of `body` by the way their axes run, each class in face order, the classes in the
/// order they are first met.
fn bend_classes(body: &Body) -> Vec<Vec<Ix>> {
    let axis = |x: Ix| match body.faces()[x as usize].surface {
        Surface::Cylinder(c) => Some(c.axis),
        _ => None,
    };
    let mut classes: Vec<Vec<Ix>> = Vec::new();
    for x in 0..body.faces().len() as Ix {
        // A bend goes on into a wall and has a face across the sheet; a cut's round wall goes only
        // into its other half, a round relief's has nothing across it.
        let goes_on = smooth(body, x).iter().any(|(y, _)| matches!(body.faces()[*y as usize].surface, Surface::Plane(_)));
        let Some(a) = axis(x).filter(|_| goes_on && crate::sketch::opposite_cylinder(body, x as usize).is_some()) else {
            continue;
        };
        match classes.iter_mut().find(|c| axis(c[0]).is_some_and(|b| crate::sketch::nearly_parallel(b, a))) {
            Some(c) => c.push(x),
            None => classes.push(vec![x]),
        }
    }
    classes
}

/// The faces of flanges on the sheet's sides (D205): bends across the sheet's own bends, each with
/// the wall beyond it, which goes on to nothing. The sheet's own bends are those all others are
/// such flanges of; of two ways to see it, the one with more bends, then the one met first. None
/// for a sheet with bends one way only (or none).
pub(crate) fn branches(body: &Body) -> BTreeSet<Ix> {
    let none = BTreeSet::new();
    let classes = bend_classes(body);
    if classes.len() < 2 {
        return none;
    }
    // A flange: its bend's strip meets two strips, one of them a wall meeting nothing else.
    let leaf = |x: Ix| -> Option<Vec<Ix>> {
        let bend = strip(body, x);
        let ways = beside(body, &bend, &none);
        let [a, b] = &ways[..] else { return None };
        let end = |t: &Vec<Ix>| matches!(body.faces()[t[0] as usize].surface, Surface::Plane(_)) && beside(body, t, &none) == [bend.clone()];
        let wall = if end(a) {
            a
        } else if end(b) {
            b
        } else {
            return None;
        };
        Some(bend.iter().chain(wall).copied().collect())
    };
    let mut best: Option<(usize, BTreeSet<Ix>)> = None;
    for (k, main) in classes.iter().enumerate() {
        let others: Option<Vec<Vec<Ix>>> =
            classes.iter().enumerate().filter(|(j, _)| *j != k).flat_map(|(_, c)| c.iter().map(|&x| leaf(x))).collect();
        let Some(others) = others else { continue };
        if best.as_ref().is_none_or(|(n, _)| main.len() > *n) {
            best = Some((main.len(), others.into_iter().flatten().collect()));
        }
    }
    best.map_or(none, |(_, b)| b)
}

/// The chain of strips through face `f`: on from its strip each way while one strip goes on, in
/// order along the sheet (not yet turned the way it is laid); the flanges on its sides
/// (`skip`, see [`branches`]) left out.
pub(crate) fn chain_through(body: &Body, f: Ix, skip: &BTreeSet<Ix>) -> Result<Vec<Vec<Ix>>, BrepError> {
    let unsupported = |m: &str| BrepError::Unsupported(format!("unfold: {m}"));
    let home = strip(body, f);
    let ways = beside(body, &home, skip);
    if ways.len() > 2 {
        return Err(unsupported("the sheet branches further than flanges on its sides: not laid out yet"));
    }
    let mut halves = Vec::new();
    for first in ways {
        let (mut prev, mut cur, mut half) = (home.clone(), first.clone(), vec![first]);
        loop {
            let on: Vec<Vec<Ix>> = beside(body, &cur, skip).into_iter().filter(|t| *t != prev).collect();
            match &on[..] {
                [] => break,
                [t] if *t == home || half.contains(t) => return Err(unsupported("the sheet closes on itself: a closed path comes later")),
                [t] => {
                    half.push(t.clone());
                    (prev, cur) = (cur, t.clone());
                }
                _ => return Err(unsupported("the sheet branches further than flanges on its sides: not laid out yet")),
            }
        }
        halves.push(half);
    }
    let mut chain: Vec<Vec<Ix>> = halves.first().map(|h| h.iter().rev().cloned().collect()).unwrap_or_default();
    chain.push(home);
    chain.extend(halves.into_iter().nth(1).into_iter().flatten());
    Ok(chain)
}

/// A region of faces going on smoothly into each other, a strip's pieces together: a side of a sheet
/// or an edge of it.
struct Region {
    faces: Vec<Ix>,
    /// Its strips join in a ring (a closed path, the rounded rim of a plate): no blank can lie flat
    /// from one.
    ring: bool,
}

/// The regions of `body`'s faces on planes, cylinders and cones, in order of their least face.
fn regions(body: &Body) -> Vec<Region> {
    let faces = body.faces();
    let plain = |x: Ix| matches!(faces[x as usize].surface, Surface::Plane(_) | Surface::Cylinder(_) | Surface::Cone(_));
    // Each face's strip: its least face of the same surface. The pieces a cut leaves keep the
    // surface bit for bit (D201), so sorted bits find them without comparing all with all.
    let bits = |x: Ix| -> [u64; 10] {
        let v = |p: Vec3| [p.x.to_bits(), p.y.to_bits(), p.z.to_bits()];
        let (kind, [a, b, c], [d, e, f], g, h, i) = match faces[x as usize].surface {
            Surface::Plane(p) => (0, v(p.origin), v(p.normal), 0, 0, 0),
            Surface::Cylinder(c) => (1, v(c.origin), v(c.axis), c.radius.to_bits(), 0, u64::from(c.convex)),
            Surface::Cone(c) => (2, v(c.origin), v(c.axis), c.radius.to_bits(), c.slope.to_bits(), u64::from(c.convex)),
            Surface::Wall(_) | Surface::Bicubic(_) | Surface::CubicWall(_) | Surface::Torus(_) => (3, [0; 3], [0; 3], 0, 0, 0),
        };
        [kind, a, b, c, d, e, f, g, h, i]
    };
    let mut sorted: Vec<([u64; 10], Ix)> = (0..faces.len() as Ix).filter(|&x| plain(x)).map(|x| (bits(x), x)).collect();
    sorted.sort_unstable();
    let mut strip_of: Vec<Ix> = (0..faces.len() as Ix).collect();
    for w in sorted.windows(2) {
        if w[0].0 == w[1].0 {
            strip_of[w[1].1 as usize] = strip_of[w[0].1 as usize];
        }
    }
    // The strips beside each other, each pair once, lower first.
    let mut pairs: BTreeSet<(Ix, Ix)> = BTreeSet::new();
    for x in (0..faces.len() as Ix).filter(|&x| plain(x)) {
        for (y, _) in smooth(body, x).into_iter().filter(|&(y, _)| plain(y)) {
            let (a, b) = (strip_of[x as usize], strip_of[y as usize]);
            if a != b {
                pairs.insert((a.min(b), a.max(b)));
            }
        }
    }
    // Joined by the pairs: a strip's root its region's least strip.
    let mut root: Vec<Ix> = (0..faces.len() as Ix).collect();
    fn find(root: &mut [Ix], mut x: Ix) -> Ix {
        while root[x as usize] != x {
            root[x as usize] = root[root[x as usize] as usize];
            x = root[x as usize];
        }
        x
    }
    // A pair joining what is already joined closes a ring: a tree has none.
    let mut rings: BTreeSet<Ix> = BTreeSet::new();
    for &(a, b) in &pairs {
        let (p, q) = (find(&mut root, a), find(&mut root, b));
        if p == q {
            rings.insert(p);
        } else {
            let (lo, hi) = (p.min(q), p.max(q));
            root[hi as usize] = lo;
            if rings.remove(&hi) {
                rings.insert(lo);
            }
        }
    }
    let mut by_root: BTreeMap<Ix, Vec<Ix>> = BTreeMap::new();
    for x in (0..faces.len() as Ix).filter(|&x| plain(x)) {
        let strip = strip_of[x as usize];
        by_root.entry(find(&mut root, strip)).or_default().push(x);
    }
    by_root.into_iter().map(|(r, faces)| Region { faces, ring: rings.contains(&r) }).collect()
}

/// The faces naming the two sides of the sheet `body` is, the front first: the two largest regions
/// of faces going on smoothly (a plate's two faces; a bent sheet's inner and outer side), however
/// they branch. The front is the side facing more toward +Z, then +Y, then +X: seen from there the
/// blank has the orientation of a sketch on XY. A solid with no two sides standing out is no sheet;
/// nor is one whose largest regions close in a ring: its caps must not pass for its sides.
pub fn sheet_sides(body: &Body) -> Result<[Ix; 2], BrepError> {
    let unsupported = |m: &str| BrepError::Unsupported(format!("unfold: {m}"));
    // Flanges on the sheet's sides are no part of the side's measure: what they add must not turn
    // which side is the front or which face it is named by.
    let skip = branches(body);
    let mut rings = 0.0_f64;
    // Each region: its area, its area vector, the face of it with the largest area.
    let mut sides: Vec<(f64, Vec3, Ix)> = Vec::new();
    for region in regions(body) {
        let faces: Vec<Ix> = region.faces.into_iter().filter(|x| !skip.contains(x)).collect();
        let area: f64 = faces.iter().map(|&x| body.face_area(x)).sum();
        if region.ring {
            rings = rings.max(area);
            continue;
        }
        let Some(&first) = faces.first() else { continue };
        let vector = faces.iter().fold(Vec3::ZERO, |s, &x| s + body.face_area_vector(x));
        let main = faces.iter().copied().max_by(|&a, &b| body.face_area(a).total_cmp(&body.face_area(b))).unwrap_or(first);
        sides.push((area, vector, main));
    }
    sides.sort_by(|a, b| b.0.total_cmp(&a.0));
    let [front, back, rest @ ..] = &sides[..] else { return Err(unsupported("fewer than two sides: not a sheet")) };
    if rest.first().is_some_and(|third| third.0 >= back.0) {
        return Err(unsupported("no two sides stand out: not a sheet"));
    }
    if rings > back.0 {
        return Err(unsupported("the sheet closes on itself: a closed path comes later"));
    }
    let toward = |v: Vec3| [v.z, v.y, v.x];
    let first = toward(front.1).iter().zip(toward(back.1)).find_map(|(a, b)| (*a != b).then_some(*a > b));
    Ok(if first == Some(false) { [back.2, front.2] } else { [front.2, back.2] })
}

/// The faces of both sides of sheet `body`: the strips of each side's tree, however it branches.
pub(crate) fn side_faces(body: &Body) -> Result<BTreeSet<Ix>, BrepError> {
    let mut out = BTreeSet::new();
    for s in sheet_sides(body)? {
        out.extend(side_of(body, s)?);
    }
    Ok(out)
}

/// The flat blank of the sheet one face of which is `face` of `body`, seen from that face's side,
/// the neutral layer of every bend at `k` of the thickness from its inside. Cuts on a bend must
/// have been sketched with the same K-factor: their pieces are then exact.
pub fn unfold(body: &Body, face: &str, k: f64) -> Result<Flat, BrepError> {
    let (f, _) = find_face(body, face)?;
    unfold_face(body, f as Ix, k)
}

/// The flat blank of sheet `body` seen from its front side, or from its back (D164).
pub fn unfold_side(body: &Body, back: bool, k: f64) -> Result<Flat, BrepError> {
    let sides = sheet_sides(body)?;
    unfold_face(body, sides[usize::from(back)], k)
}

/// The tree of strips of the side of the sheet that strip `root` is on: each strip off the one it
/// was reached from, across a bend line. A strip reached twice closes a ring: no blank lies flat.
pub(crate) fn tree(body: &Body, root: Vec<Ix>) -> Result<Vec<Node>, BrepError> {
    let mut owner: BTreeMap<Ix, usize> = root.iter().map(|&x| (x, 0)).collect();
    let mut nodes = vec![Node { faces: root, parent: None }];
    let mut i = 0;
    while i < nodes.len() {
        for x in nodes[i].faces.clone() {
            for (y, h) in smooth(body, x) {
                if matches!(body.faces()[y as usize].surface, Surface::Wall(_)) {
                    continue;
                }
                match owner.get(&y) {
                    Some(&j) if j == i || nodes[i].parent.is_some_and(|p| p.0 == j) || nodes[j].parent.is_some_and(|p| p.0 == i) => {}
                    Some(_) => return Err(BrepError::Unsupported("unfold: the sheet closes on itself: a closed path comes later".into())),
                    None => {
                        let faces: Vec<Ix> = strip(body, y).into_iter().filter(|z| !owner.contains_key(z)).collect();
                        owner.extend(faces.iter().map(|&z| (z, nodes.len())));
                        nodes.push(Node { faces, parent: Some((i, h)) });
                    }
                }
            }
        }
        i += 1;
    }
    Ok(nodes)
}

/// The angle of bend `faces` about `turn` and where it starts: by the arc of its outline (a cap's
/// edge) from bend line to bend line, on each of `beside`, the strips next to it. Laid from a bend
/// line `entry`, it starts there. A bend cut across at both its sides (D202), or relieved at both
/// its corners (D229), has no such edge left: its angle is then the turn between its bend lines.
fn bend_span(body: &Body, faces: &[Ix], c: Cylinder, turn: Vec3, entry: Option<Vec3>, beside: &[&[Ix]]) -> Result<(f64, Vec3), BrepError> {
    let he = |h: Ix| body.half_edges()[h as usize];
    let on_line = |v: Ix, t: &[Ix]| t.iter().any(|&y| body.face_loops(y).flat_map(|l| body.loop_half_edges(l)).any(|g| he(g).origin == v));
    let arc = faces.iter().flat_map(|&x| body.loop_half_edges(body.faces()[x as usize].first_loop)).find_map(|h| {
        let e = &body.edges()[he(h).edge as usize];
        let arc = body.edge_arc(e)?;
        let arc = if e.half == h { arc } else { arc.reversed() };
        let (v, w) = (he(h).origin, he(body.next(h)).origin);
        // Each bend line there is (a rolled sheet alone has none) holds an end of it.
        let whole = [v, w].iter().filter(|&&x| beside.iter().any(|t| on_line(x, t))).count() >= beside.len();
        whole.then(|| (arc, body.point(v), body.point(w)))
    });
    if let Some((arc, p, q)) = arc {
        return Ok((arc.sweep(p, q), entry.unwrap_or(if arc.axis.dot(turn) > 0.0 { p } else { q })));
    }
    let line = |t: &[Ix]| seam(body, faces, t).map(|(_, h)| body.point(he(h).origin));
    let exit = beside.iter().filter_map(|t| line(t)).find(|&q| Some(q) != entry);
    let (Some(from), Some(to)) = (entry, exit) else { return Err(BrepError::Unsupported("unfold: a bend without an edge across it".into())) };
    let radial = |q: Vec3| {
        let w = q - c.origin;
        unit(w - c.axis * w.dot(c.axis))
    };
    let (u, v, t) = (radial(from), radial(to), unit(turn));
    Ok((libm::atan2(t.dot(u.cross(v)), u.dot(v)).abs(), from))
}

/// Where strip `s` meets strip `t`: a face of `s` and its half-edge on the bend line.
fn seam(body: &Body, s: &[Ix], t: &[Ix]) -> Option<(Ix, Ix)> {
    s.iter().find_map(|&x| smooth(body, x).into_iter().find(|(y, _)| t.contains(y)).map(|(_, h)| (x, h)))
}

/// How node `i` of `nodes` lies, and the way it goes on from its bend line, from the way its parent
/// `from` lies: the bend line stays where it
/// is on the blank and the strip goes on across it. A bend line along an axis of the parent keeps
/// that axis bit for bit, so bend lines of a sheet with square turns stay exactly on the blank's
/// axes.
fn lay_from(body: &Body, nodes: &[Node], i: usize, from: Lay, h: Ix, k: f64) -> Result<(Lay, Vec2), BrepError> {
    let unsupported = |m: &str| BrepError::Unsupported(format!("unfold: {m}"));
    let he = |g: Ix| body.half_edges()[g as usize];
    let normal = |x: Ix, p: Vec3| unit(body.faces()[x as usize].surface.normal_at(p));
    let face_of = |g: Ix| body.loops()[he(g).loop_ix as usize].face;
    let node = &nodes[i];
    let sign = |x: f64| if x > 0.0 { 1.0 } else { -1.0 };
    let chord = body.point(he(body.next(h)).origin) - body.point(he(h).origin);
    // Along the axis of the bend on either side of the line: its ends may be where a cut crosses
    // it, off the axis's direction by rounding. Two planes never meet at a bend line.
    let axis = [face_of(h), face_of(he(h).twin)].iter().find_map(|&x| match body.faces()[x as usize].surface {
        Surface::Cylinder(c) => Some(unit(c.axis)),
        _ => None,
    });
    let along = axis.map(|a| a * sign(a.dot(chord))).ok_or_else(|| unsupported("a bend line off a cylinder"))?;
    // The line's direction `d`, `v` on the blank, and `dir` as the half-edge runs; `u` across it,
    // away from the parent: the parent lies to the left of the half-edge, seen from outside.
    let (d, v, u, dir) = match from {
        Lay::Plane { ex, ey, .. } => {
            let (d, v) = if crate::sketch::parallel(along, ey) {
                (ey, Vec2::new(0.0, 1.0))
            } else if crate::sketch::parallel(along, ex) {
                (ex, Vec2::new(1.0, 0.0))
            } else {
                let (x, y) = (along.dot(ex), along.dot(ey));
                let n = libm::sqrt(x * x + y * y);
                (along, Vec2::new(x / n, y / n))
            };
            let dir = d * sign(along.dot(d));
            let away = dir.cross(normal(face_of(h), body.point(he(h).origin)));
            let s = sign(away.dot(ex) * v.y - away.dot(ey) * v.x);
            (d, v, Vec2::new(s * v.y, -s * v.x), dir)
        }
        Lay::Bend { d, u, v, .. } => (d, v, u, d * sign(along.dot(d))),
    };
    let (x, g) = seam(body, &node.faces, &nodes[node.parent.map_or(0, |p| p.0)].faces)
        .ok_or_else(|| BrepError::Invalid("unfold: no bend line between strips of the sheet".into()))?;
    let line = body.point(he(g).origin);
    let o = from.at(line);
    let on = unit(dir.cross(normal(x, line)));
    match body.faces()[x as usize].surface {
        Surface::Plane(_) => {
            let (mx, my) = (on * u.x + d * v.x, on * u.y + d * v.y);
            Ok((Lay::Plane { o, start: line, ex: mx, ey: my }, u))
        }
        Surface::Cylinder(c) => {
            let w = line - c.origin;
            let start = unit(w - c.axis * w.dot(c.axis));
            let axis = d * sign(start.cross(on).dot(d));
            let beside: Vec<&[Ix]> = nodes
                .iter()
                .enumerate()
                .filter(|(j, n)| Some(*j) == node.parent.map(|p| p.0) || n.parent.is_some_and(|p| p.0 == i))
                .map(|(_, n)| &n.faces[..])
                .collect();
            let (span, _) = bend_span(body, &node.faces, c, axis, Some(line), &beside)?;
            let (_, other) = opposite_cylinder(body, x as usize).ok_or_else(|| unsupported("a bend without the face across the sheet"))?;
            Ok((Lay::Bend { o, line, d, u, v, origin: c.origin, axis, start, span, neutral: neutral(c.radius, other.radius, k) }, u))
        }
        Surface::Cone(_) => Err(unsupported("a cone joined to other faces of a sheet")),
        Surface::Torus(_) => Err(unsupported("a torus or sphere in a sheet")),
        Surface::Bicubic(_) | Surface::CubicWall(_) | Surface::Wall(_) => Err(unsupported("the wall of a cut is not a face of the sheet")),
    }
}

/// How each of `nodes` lies, the first as `root`, each other from its parent; with the way each goes
/// on across its bend line on the blank.
pub(crate) fn lay_tree(body: &Body, nodes: &[Node], root: Lay, k: f64) -> Result<Vec<(Lay, Vec2)>, BrepError> {
    let mut lays: Vec<(Lay, Vec2)> = Vec::with_capacity(nodes.len());
    for (i, node) in nodes.iter().enumerate() {
        lays.push(match node.parent {
            Some((p, h)) => lay_from(body, nodes, i, lays[p].0, h, k)?,
            None => (root, Vec2::new(0.0, 0.0)),
        });
    }
    Ok(lays)
}

/// The faces of the side of sheet `body` that face `f` is on: the strips of its tree.
pub(crate) fn side_of(body: &Body, f: Ix) -> Result<BTreeSet<Ix>, BrepError> {
    Ok(tree(body, strip(body, f))?.into_iter().flat_map(|n| n.faces).collect())
}

/// The direction the blank's Y runs along and the strip it is laid from. A sheet that is a chain
/// (with flanges on its sides) keeps Y along its bends. One that branches further takes Y along the
/// class of the most bends, or up the strip as a sketch would see it if none lies along it.
pub(crate) fn axes(body: &Body, f: Ix, chain: Option<Vec<Vec<Ix>>>) -> Result<(Vec3, Vec<Ix>), BrepError> {
    let unsupported = |m: &str| BrepError::Unsupported(format!("unfold: {m}"));
    let surface = |x: Ix| body.faces()[x as usize].surface;
    let is_plane = |x: Ix| matches!(surface(x), Surface::Plane(_));
    // Y up the face, world +Z projected onto it; +Y on a face lying flat.
    let upright = |x: Ix| {
        let n = unit(
            surface(x).normal_at(body.point(body.half_edges()[body.loop_half_edges(body.faces()[x as usize].first_loop).start as usize].origin)),
        );
        let up = if n.cross(Vec3::new(0.0, 0.0, 1.0)) == Vec3::ZERO { Vec3::new(0.0, 1.0, 0.0) } else { Vec3::new(0.0, 0.0, 1.0) };
        unit(up - n * (up.dot(n) / n.dot(n)))
    };
    let cylinder = |x: Ix| match surface(x) {
        Surface::Cylinder(c) => Some(c.axis),
        _ => None,
    };
    // A chain keeps Y along its bends only if they all run one way: a tab's bend on a wall's end,
    // not along the wall's plane, is no axis of the blank (D233).
    let one_way = |c: &Vec<Vec<Ix>>| {
        let mut bends = c.iter().flatten().filter_map(|&x| cylinder(x));
        bends.next().is_none_or(|first| bends.all(|a| crate::sketch::nearly_parallel(first, a)))
    };
    if let Some(mut chain) = chain.filter(one_way) {
        let beside = |x: Ix| smooth(body, x).into_iter().find_map(|(y, _)| cylinder(y));
        let a = unit(chain.iter().flatten().find_map(|&x| cylinder(x)).or_else(|| beside(f)).unwrap_or_else(|| upright(chain[0][0])));
        if is_plane(f) {
            return Ok((a, strip(body, f)));
        }
        if let Some(wall) = chain.iter().find(|s| is_plane(s[0])) {
            return Ok((a, wall.clone()));
        }
        // All rolled: laid from the end `a × n` points away from.
        if chain.len() > 1 {
            let he = |h: Ix| body.half_edges()[h as usize];
            if let Some((x, h)) = seam(body, &chain[0], &chain[1]) {
                let m = (body.point(he(h).origin) + body.point(he(body.next(h)).origin)) * 0.5;
                if (m - centroid(body, x)).dot(a.cross(surface(x).normal_at(m))) < 0.0 {
                    chain.reverse();
                }
            }
        }
        return Ok((a, chain[0].clone()));
    }
    let nodes = tree(body, strip(body, f))?;
    let root = nodes.iter().find(|n| is_plane(n.faces[0])).ok_or_else(|| unsupported("a branching sheet with no flat wall"))?.faces.clone();
    // Y along the class of the most bends, the first of equals, as for a chain: a tray keeps its
    // blank's way as rims go on. A class square to the strip has no direction along it.
    let n = surface(root[0])
        .normal_at(body.point(body.half_edges()[body.loop_half_edges(body.faces()[root[0] as usize].first_loop).start as usize].origin));
    let mut classes = bend_classes(body);
    classes.sort_by_key(|c| std::cmp::Reverse(c.len()));
    let a = classes.iter().filter_map(|c| cylinder(c[0])).find(|&a| !crate::sketch::parallel(a, n)).map_or_else(
        || upright(root[0]),
        |a| {
            let n = unit(n);
            a - n * a.dot(n)
        },
    );
    Ok((unit(a), root))
}

fn unfold_face(body: &Body, f: Ix, k: f64) -> Result<Flat, BrepError> {
    let unsupported = |m: &str| BrepError::Unsupported(format!("unfold: {m}"));
    if !(0.0..=1.0).contains(&k) {
        return Err(BrepError::Degenerate(format!("a K-factor lies between 0 and 1, got {k}")));
    }
    let he = |h: Ix| body.half_edges()[h as usize];
    let face_of = |h: Ix| body.loops()[he(h).loop_ix as usize].face;
    let normal = |x: Ix, p: Vec3| body.faces()[x as usize].surface.normal_at(p);
    let id = |x: Ix| body.faces()[x as usize].id;
    let chain = chain_through(body, f, &branches(body)).ok();
    if let Some(chain) = chain.as_ref().filter(|c| c.iter().flatten().any(|&x| matches!(body.faces()[x as usize].surface, Surface::Cone(_)))) {
        return match &chain[..] {
            [one] if one.len() == 1 => cone_blank(body, one[0], k),
            _ => Err(unsupported("a cone joined to other faces of a sheet")),
        };
    }
    let (a, root) = axes(body, f, chain)?;
    let nodes = tree(body, root)?;
    let root_lay = {
        let node = &nodes[0];
        let x = node.faces[0];
        let at = body.point(he(body.loop_half_edges(body.faces()[x as usize].first_loop).start).origin);
        match body.faces()[x as usize].surface {
            Surface::Plane(p) => {
                let ex = unit(a.cross(unit(p.normal)));
                let points = node.faces.iter().flat_map(|&x| body.loop_points(body.faces()[x as usize].first_loop));
                let start = points.min_by(|p, q| p.dot(ex).total_cmp(&q.dot(ex))).unwrap_or(at);
                Lay::Plane { o: Vec2::new(0.0, 0.0), start, ex, ey: a }
            }
            Surface::Cylinder(c) => {
                let axis = unit(a * if c.convex { 1.0 } else { -1.0 });
                let beside: Vec<&[Ix]> = nodes.iter().filter(|n| n.parent.is_some_and(|p| p.0 == 0)).map(|n| &n.faces[..]).collect();
                let (span, from) = bend_span(body, &node.faces, c, axis, None, &beside)?;
                let w = from - c.origin;
                let start = unit(w - axis * w.dot(axis));
                let (_, other) = opposite_cylinder(body, x as usize).ok_or_else(|| unsupported("a bend without the face across the sheet"))?;
                Lay::Bend {
                    o: Vec2::new(0.0, 0.0),
                    line: from,
                    d: a,
                    u: Vec2::new(1.0, 0.0),
                    v: Vec2::new(0.0, 1.0),
                    origin: c.origin,
                    axis,
                    start,
                    span,
                    neutral: neutral(c.radius, other.radius, k),
                }
            }
            Surface::Cone(_) => return Err(unsupported("a cone in a chain of the sheet")),
            Surface::Torus(_) => return Err(unsupported("a torus or sphere in a chain of the sheet")),
            Surface::Bicubic(_) | Surface::CubicWall(_) | Surface::Wall(_) => {
                return Err(unsupported("the wall of a cut is not a face of the sheet"));
            }
        }
    };
    let lays: Vec<Lay> = lay_tree(body, &nodes, root_lay, k)?.into_iter().map(|l| l.0).collect();
    let laid: Vec<(usize, Ix, Lay)> = nodes.iter().zip(&lays).enumerate().flat_map(|(i, (n, &l))| n.faces.iter().map(move |&x| (i, x, l))).collect();
    // Every vertex where the first face of the tree that has it lays it.
    let mut at: BTreeMap<Ix, Vec2> = BTreeMap::new();
    for (_, x, l) in &laid {
        for lp in body.face_loops(*x) {
            for h in body.loop_half_edges(lp) {
                let v = he(h).origin;
                at.entry(v).or_insert_with(|| l.at(body.point(v)));
            }
        }
    }
    let in_tree: BTreeSet<Ix> = laid.iter().map(|l| l.1).collect();
    // The piece of edge `h` of face `x`, as its loop runs.
    let piece = |x: Ix, l: &Lay, h: Ix| -> Result<FlatPiece, BrepError> {
        let (from, to) = (at[&he(h).origin], at[&he(body.next(h)).origin]);
        let e = &body.edges()[he(h).edge as usize];
        let curve = body.edge_curve(e).map(|c| if e.half == h { c } else { c.reversed() });
        Ok(match (curve, l) {
            (None, _) | (Some(Curve::Arc(_)), Lay::Bend { .. }) => FlatPiece::Line(from, to),
            (Some(Curve::Arc(arc)), Lay::Plane { .. }) => {
                let n = normal(x, body.point(he(h).origin));
                arc_piece(l.at(arc.center), from, to, arc.axis.dot(n) > 0.0)
            }
            (Some(Curve::Rolled { piece, .. }), Lay::Bend { neutral, axis, d, u, v, .. }) => {
                if piece.dev.neutral != *neutral {
                    return Err(unsupported("a cut was made with another K-factor"));
                }
                match piece.arc {
                    None if piece.trace.is_some() => {
                        // Chords within the deviation.
                        let n = piece.polyline(POLYLINE_DEVIATION);
                        let inner = (1..n).map(|k| l.at(piece.dev.point(piece.at(k as f64 / n as f64).0, *neutral)));
                        FlatPiece::Polyline(std::iter::once(from).chain(inner).chain([to]).collect())
                    }
                    None => FlatPiece::Line(from, to),
                    Some(pa) => {
                        // Lengths of a development are the blank's, so the centre is found on it,
                        // not through space (one beyond the bend would wrap round its cylinder).
                        let o = l.at(piece.dev.point(Vec2::new(0.0, 0.0), *neutral));
                        let su = if piece.dev.axis.dot(*axis) > 0.0 { 1.0 } else { -1.0 };
                        let sv = if piece.dev.axis.dot(*d) > 0.0 { 1.0 } else { -1.0 };
                        let (a, b) = (su * pa.center.x, sv * pa.center.y);
                        let center = Vec2::new(o.x + u.x * a + v.x * b, o.y + u.y * a + v.y * b);
                        let keeps = su * sv * (u.x * v.y - u.y * v.x) > 0.0;
                        arc_piece(center, from, to, pa.ccw == keeps)
                    }
                }
            }
            (Some(Curve::Rolled { .. }), Lay::Plane { .. }) => return Err(unsupported("a rolled edge on a plane face")),
            (Some(Curve::Cubic(_)), _) => return Err(unsupported("unfolding a cubic edge")),
        })
    };
    // The outline: the faces' outer edges not shared along the chain, joined at their vertices; a
    // run of lines along one face of the body (a cap, an end) is one line.
    let mut edges: BTreeMap<Ix, (Ix, FlatPiece, Ix)> = BTreeMap::new();
    let mut holes: Vec<(FlatPiece, TopoId)> = Vec::new();
    // Every piece around the metal with the strip it is of and the ends its loop gives it.
    let mut rims: Vec<(usize, FlatPiece, [Vec2; 2])> = Vec::new();
    let mut bend_centers = Vec::new();
    for &(node, x, ref l) in &laid {
        let face = &body.faces()[x as usize];
        let center_axis = match (*l, face.surface) {
            (Lay::Bend { o, u, v, span, neutral, .. }, Surface::Cylinder(c)) if nodes.len() > 1 => {
                let a = 0.5 * span * neutral;
                let from = Vec2::new(o.x + a * u.x, o.y + a * u.y);
                Some((from, v, BendDirection::from_inner_side(!c.convex)))
            }
            _ => None,
        };
        let mut limits = [f64::INFINITY, f64::NEG_INFINITY];
        for lp in body.face_loops(x) {
            // A hole with a strip going on from it (a flange on its edge) is part of the outline.
            let outline = lp == body.faces()[x as usize].first_loop || body.loop_half_edges(lp).any(|h| in_tree.contains(&face_of(he(h).twin)));
            let mut pieces = Vec::new();
            for h in body.loop_half_edges(lp) {
                let beside = face_of(he(h).twin);
                if in_tree.contains(&beside) {
                    continue;
                }
                let p = piece(x, l, h)?;
                if let Some((from, axis, _)) = center_axis
                    && lp == face.first_loop
                {
                    extend_bend_center(&p, from, axis, &mut limits);
                }
                rims.push((node, p.clone(), [at[&he(h).origin], at[&he(body.next(h)).origin]]));
                if outline {
                    edges.insert(he(h).origin, (he(body.next(h)).origin, p, beside));
                } else {
                    pieces.push((p, id(beside)));
                }
            }
            if outline {
                continue;
            }
            match hole_circle(pieces.iter().map(|p| &p.0)) {
                Some(c) => holes.push((c, run_name(pieces.iter().map(|p| p.1)))),
                None => holes.extend(pieces),
            }
        }
        if let Some((from, axis, direction)) = center_axis
            && limits[0] < limits[1]
        {
            bend_centers.push(BendCenter { ends: limits.map(|s| Vec2::new(from.x + axis.x * s, from.y + axis.y * s)), face: face.id, direction });
        }
    }
    let mut outline: Vec<(FlatPiece, TopoId, [Vec2; 2])> = Vec::new();
    // Where each closed cycle of the outline lies in it.
    let mut cycles: Vec<Range<usize>> = Vec::new();
    while let Some((&v0, _)) = edges.iter().next() {
        let mut v = v0;
        let mut cycle: Vec<(FlatPiece, Vec2, Ix)> = Vec::new();
        while let Some((to, p, beside)) = edges.remove(&v) {
            cycle.push((p, at[&v], beside));
            v = to;
        }
        if v != v0 {
            return Err(BrepError::Invalid("unfold: the outline does not close".into()));
        }
        let begin = outline.len();
        joined(body, cycle, &mut outline);
        cycles.push(begin..outline.len());
    }
    // The corner of the outline at the origin.
    let (lo, hi) = bounds(outline.iter().flat_map(|(p, ..)| p.key_points()));
    // The outer cycle holds the others: the one with the largest box.
    let area = |r: &Range<usize>| {
        let (lo, hi) = bounds(outline[r.clone()].iter().flat_map(|(p, ..)| p.key_points()));
        (hi.x - lo.x) * (hi.y - lo.y)
    };
    let outer = cycles.iter().max_by(|p, q| area(p).total_cmp(&area(q))).cloned().unwrap_or(0..0);
    let shift = |p: Vec2| Vec2::new(p.x - lo.x, p.y - lo.y);
    for center in &mut bend_centers {
        center.ends = center.ends.map(shift);
    }
    // Each tangency between strips is a bend line. Named by the strips in the order X grows across it, or else from
    // the strip it is laid off, so a name stays when the tree is rooted elsewhere. Those across X
    // first, by X, then the others by Y.
    let first_id = |st: &[Ix]| st.iter().map(|&x| id(x)).min();
    let bend_id = |a: TopoId, b: TopoId| TopoId::derive("flat.bend").id(a).id(b).finish();
    let mut bend_lines: Vec<(bool, f64, [Vec2; 2], TopoId)> = Vec::new();
    for node in &nodes {
        let Some((p, _)) = node.parent else { continue };
        let parent = &nodes[p].faces;
        // A cut can interrupt a tangency of the same two panels without changing its guide.
        // When the same cylinder carries separate coplanar panels, each tab needs its own guide
        // on both sides of the bend.
        let cylindrical = |f: Ix| matches!(body.faces()[f as usize].surface, Surface::Cylinder(_));
        let bend = if cylindrical(node.faces[0]) { &node.faces } else { parent };
        let separate_panels = bend.len() > 1
            && cylindrical(bend[0])
            && beside(body, bend, &BTreeSet::new()).iter().any(|s| s.len() > 1 && matches!(body.faces()[s[0] as usize].surface, Surface::Plane(_)));
        let mut seams: BTreeMap<Option<TopoId>, Vec<Vec2>> = BTreeMap::new();
        for &x in &node.faces {
            for h in body.face_loops(x).flat_map(|l| body.loop_half_edges(l)) {
                let y = face_of(he(h).twin);
                if !parent.contains(&y) {
                    continue;
                }
                let cylinder = separate_panels.then(|| if cylindrical(x) { x } else { y });
                seams.entry(cylinder.map(id)).or_default().extend([at[&he(h).origin], at[&he(body.next(h)).origin]]);
            }
        }
        let on = centroid_laid(&node.faces, &at, body);
        let (Some(first), Some(second)) = (first_id(parent), first_id(&node.faces)) else { continue };
        let split = seams.len() > 1;
        for (cylinder, seam) in seams {
            let box_ = bounds(seam.iter().copied());
            let across_x = box_.1.y - box_.0.y >= box_.1.x - box_.0.x;
            let key = |q: &&Vec2| if across_x { q.y } else { q.x };
            let (Some(&low), Some(&high)) =
                (seam.iter().min_by(|a, b| key(a).total_cmp(&key(b))), seam.iter().max_by(|a, b| key(a).total_cmp(&key(b))))
            else {
                continue;
            };
            let base = if across_x && on.x < low.x { bend_id(second, first) } else { bend_id(first, second) };
            let name = match cylinder {
                Some(face) if split => TopoId::derive("flat.bend.segment").id(base).id(face).finish(),
                _ => base,
            };
            bend_lines.push((!across_x, if across_x { low.x } else { low.y }, [shift(low), shift(high)], name));
        }
    }
    bend_lines.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
    let (bends, bend_ids): (Vec<[Vec2; 2]>, Vec<TopoId>) = bend_lines.into_iter().map(|(_, _, line, name)| (line, name)).unzip();
    let parents: Vec<Option<usize>> = nodes.iter().map(|n| n.parent.map(|p| p.0)).collect();
    let overlaps = overlaps(&parents, &rims).into_iter().map(|b| b.map(shift)).collect();
    let (pieces, ids) = outline.iter().map(|(p, i, _)| (p, i)).chain(holes.iter().map(|(p, i)| (p, i))).map(|(p, i)| (p.shifted(lo), *i)).unzip();
    let ends = outline[outer.clone()].iter().map(|(.., e)| e.map(shift)).collect();
    // The face the blank is laid from, if a plane: a point of it at (X, Y) of the blank is `start`
    // and the offsets from where it lies, so a sketch frame that gives (X, Y) the same is this.
    let home = nodes[0].faces.contains(&f).then_some(lays[0]).and_then(|l| Some((id(f), l.frame(lo)?)));
    let mut planes = Vec::new();
    let mut plane_faces = Vec::new();
    for (node, l) in nodes.iter().zip(lays) {
        if let Some(frame) = l.frame(lo) {
            let wall = planes.len();
            plane_faces.extend(node.faces.iter().map(|&f| (id(f), wall)));
            planes.push(frame);
        }
    }
    Ok(Flat {
        k_factor: k,
        bend_centers,
        overlaps,
        planes,
        plane_faces,
        ..Flat::new(pieces, ids, Vec2::new(hi.x - lo.x, hi.y - lo.y), bends, bend_ids, (outer, ends), home)
    })
}

/// Extend the axial range with points where the developed outer rim meets the bend center.
fn extend_bend_center(piece: &FlatPiece, from: Vec2, axis: Vec2, limits: &mut [f64; 2]) {
    let to = Vec2::new(from.x + axis.x, from.y + axis.y);
    let carrier = Carrier::Line(from, to);
    let mut extend = |p: Vec2| {
        let s = (p.x - from.x) * axis.x + (p.y - from.y) * axis.y;
        limits[0] = limits[0].min(s);
        limits[1] = limits[1].max(s);
    };
    let mut segment = |a: Vec2, b: Vec2| {
        let side_a = orient2d(from, to, a);
        let side_b = orient2d(from, to, b);
        if side_a == Sign::Zero {
            extend(a);
        }
        if side_b == Sign::Zero {
            extend(b);
        }
        if side_a != Sign::Zero && side_b != Sign::Zero && side_a != side_b {
            crossings(carrier, Carrier::Line(a, b)).into_iter().for_each(&mut extend);
        }
    };
    match piece {
        FlatPiece::Line(a, b) => segment(*a, *b),
        FlatPiece::Polyline(points) => points.windows(2).for_each(|w| segment(w[0], w[1])),
        FlatPiece::Spline { degree, control_points, .. } => {
            FlatPiece::sample_spline(*degree, control_points, 12).windows(2).for_each(|w| segment(w[0], w[1]));
        }
        FlatPiece::Circle { center, radius } => crossings(carrier, Carrier::Circle(*center, *radius)).into_iter().for_each(extend),
        FlatPiece::Arc { center, radius, start, end } => {
            for p in crossings(carrier, Carrier::Circle(*center, *radius)) {
                let angle = libm::atan2(p.y - center.y, p.x - center.x);
                if (angle - start).rem_euclid(TAU) <= (end - start).rem_euclid(TAU) {
                    extend(p);
                }
            }
        }
    }
}

/// The middle of the laid vertices of the outlines of `faces`.
fn centroid_laid(faces: &[Ix], at: &BTreeMap<Ix, Vec2>, body: &Body) -> Vec2 {
    let (mut sum, mut n) = (Vec2::new(0.0, 0.0), 0.0);
    for h in faces.iter().flat_map(|&x| body.loop_half_edges(body.faces()[x as usize].first_loop)) {
        let q = at[&body.half_edges()[h as usize].origin];
        sum = Vec2::new(sum.x + q.x, sum.y + q.y);
        n += 1.0;
    }
    Vec2::new(sum.x / n, sum.y / n)
}

/// Where strips lie on one another: a box about each place, in no order but a fixed one. Strips whose
/// boxes are apart are not looked into, so a sheet with thousands of holes pays nothing for them
/// unless the strip holding them meets another. Whether two edges cross is an exact predicate, on
/// chords of arcs within [`POLYLINE_DEVIATION`]; edges that only touch or run along each other leave
/// no metal on metal.
fn overlaps(parents: &[Option<usize>], rims: &[(usize, FlatPiece, [Vec2; 2])]) -> Vec<[Vec2; 2]> {
    let strips = parents.len();
    if strips < 2 {
        return Vec::new();
    }
    // Each strip's box, with what an arc bulges beyond its ends.
    let mut boxes = vec![(Vec2::new(f64::INFINITY, f64::INFINITY), Vec2::new(f64::NEG_INFINITY, f64::NEG_INFINITY)); strips];
    for (i, p, ends) in rims {
        let reach = match *p {
            FlatPiece::Arc { center, radius, .. } | FlatPiece::Circle { center, radius } => {
                vec![Vec2::new(center.x - radius, center.y - radius), Vec2::new(center.x + radius, center.y + radius)]
            }
            FlatPiece::Polyline(ref q) => q.clone(),
            FlatPiece::Spline { degree, ref control_points, .. } => FlatPiece::sample_spline(degree, control_points, 12),
            FlatPiece::Line(..) => Vec::new(),
        };
        for q in ends.iter().copied().chain(reach) {
            let b = &mut boxes[*i];
            *b = (Vec2::new(b.0.x.min(q.x), b.0.y.min(q.y)), Vec2::new(b.1.x.max(q.x), b.1.y.max(q.y)));
        }
    }
    let apart = |a: (Vec2, Vec2), b: (Vec2, Vec2)| a.1.x <= b.0.x || b.1.x <= a.0.x || a.1.y <= b.0.y || b.1.y <= a.0.y;
    let mut pairs: Vec<(usize, usize)> = Vec::new();
    for j in 0..strips {
        for i in 0..j {
            // A strip and the next lie on the two sides of their bend line.
            if !apart(boxes[i], boxes[j]) && parents[j] != Some(i) && parents[i] != Some(j) {
                pairs.push((i, j));
            }
        }
    }
    // Each strip's chords once, only if it is in a pair.
    let mut chords: BTreeMap<usize, Vec<[Vec2; 2]>> = pairs.iter().flat_map(|&(i, j)| [(i, Vec::new()), (j, Vec::new())]).collect();
    for (i, p, ends) in rims {
        if let Some(c) = chords.get_mut(i) {
            c.extend(chords_of(p, *ends));
        }
    }
    let mut found: Vec<(Vec2, Vec2)> = Vec::new();
    for (i, j) in pairs {
        // Only what reaches where the two boxes meet can cross.
        let common = (
            Vec2::new(boxes[i].0.x.max(boxes[j].0.x), boxes[i].0.y.max(boxes[j].0.y)),
            Vec2::new(boxes[i].1.x.min(boxes[j].1.x), boxes[i].1.y.min(boxes[j].1.y)),
        );
        let within = |c: &&[Vec2; 2]| {
            let [p, q] = **c;
            p.x.max(q.x) >= common.0.x && p.x.min(q.x) <= common.1.x && p.y.max(q.y) >= common.0.y && p.y.min(q.y) <= common.1.y
        };
        let a: Vec<&[Vec2; 2]> = chords[&i].iter().filter(within).collect();
        let b: Vec<&[Vec2; 2]> = chords[&j].iter().filter(within).collect();
        let crossing = a.iter().any(|&&[p, q]| {
            b.iter().any(|&&[r, s]| {
                if p.x.max(q.x) < r.x.min(s.x) || r.x.max(s.x) < p.x.min(q.x) || p.y.max(q.y) < r.y.min(s.y) || r.y.max(s.y) < p.y.min(q.y) {
                    return false;
                }
                let opposite = |u: Sign, v: Sign| matches!((u, v), (Sign::Positive, Sign::Negative) | (Sign::Negative, Sign::Positive));
                opposite(orient2d(p, q, r), orient2d(p, q, s)) && opposite(orient2d(r, s, p), orient2d(r, s, q))
            })
        });
        // The place is where the two strips meet, not only where their edges cross.
        if crossing {
            found.push(common);
        }
    }
    // Boxes sharing metal are one place: a wall and its bend lying on the same neighbour.
    let mut merged: Vec<(Vec2, Vec2)> = Vec::new();
    for mut b in found {
        while let Some(k) = merged.iter().position(|m| m.0.x <= b.1.x && b.0.x <= m.1.x && m.0.y <= b.1.y && b.0.y <= m.1.y) {
            let m = merged.swap_remove(k);
            b = (Vec2::new(m.0.x.min(b.0.x), m.0.y.min(b.0.y)), Vec2::new(m.1.x.max(b.1.x), m.1.y.max(b.1.y)));
        }
        merged.push(b);
    }
    merged.sort_by(|a, b| a.0.x.total_cmp(&b.0.x).then(a.0.y.total_cmp(&b.0.y)));
    merged.into_iter().map(|b| [b.0, b.1]).collect()
}

/// A piece as straight segments, its ends the very vertices of its loop, so a neighbour's segment
/// shares them bit for bit and does not cross it there.
fn chords_of(p: &FlatPiece, [from, to]: [Vec2; 2]) -> Vec<[Vec2; 2]> {
    let inner: Vec<Vec2> = match *p {
        FlatPiece::Line(..) => Vec::new(),
        FlatPiece::Polyline(ref q) => q[1..q.len() - 1].to_vec(),
        FlatPiece::Spline { degree, ref control_points, .. } => {
            let q = FlatPiece::sample_spline(degree, control_points, 16);
            if q.len() > 2 { q[1..q.len() - 1].to_vec() } else { Vec::new() }
        }
        FlatPiece::Circle { center, radius } => {
            return chords_of(&FlatPiece::Arc { center, radius, start: 0.0, end: TAU }, [Vec2::new(center.x + radius, center.y); 2]);
        }
        FlatPiece::Arc { center, radius, start, end } => {
            let sweep = (end - start).rem_euclid(TAU);
            let sweep = if sweep == 0.0 { TAU } else { sweep };
            // A chord over an angle `a` strays `r(1 − cos(a/2))`, about `r a²/8`.
            let n = (sweep / libm::sqrt(8.0 * POLYLINE_DEVIATION / radius)).ceil().max(2.0) as usize;
            let on = |k: usize| {
                let (sn, cs) = libm::sincos(start + sweep * k as f64 / n as f64);
                Vec2::new(center.x + radius * cs, center.y + radius * sn)
            };
            let mut q: Vec<Vec2> = (1..n).map(on).collect();
            // Counterclockwise from `start`: reversed if the loop runs the other way.
            let far = |a: Vec2, b: Vec2| (a.x - b.x) * (a.x - b.x) + (a.y - b.y) * (a.y - b.y);
            if far(on(0), from) > far(on(0), to) {
                q.reverse();
            }
            q
        }
    };
    let points: Vec<Vec2> = std::iter::once(from).chain(inner).chain([to]).collect();
    points.windows(2).map(|w| [w[0], w[1]]).collect()
}

/// The lowest and highest corners of the box around `points`.
pub(crate) fn bounds(points: impl Iterator<Item = Vec2>) -> (Vec2, Vec2) {
    points.fold((Vec2::new(f64::INFINITY, f64::INFINITY), Vec2::new(f64::NEG_INFINITY, f64::NEG_INFINITY)), |(lo, hi), p| {
        (Vec2::new(lo.x.min(p.x), lo.y.min(p.y)), Vec2::new(hi.x.max(p.x), hi.y.max(p.y)))
    })
}

/// The flat blank of a rolled cone (D207), face `f` its inner or outer face: an annular sector,
/// arcs about where the apex of its neutral layer lies, at `k` of the thickness from the inside.
/// A point of the cone lies on the blank by its distance from that apex along the cone (its ends
/// are square to the cone, so a whole end lies at one distance) and by its angle about the axis,
/// shrunk by the cone's sine. The sector hangs below its apex, seen from the face's side.
fn cone_blank(body: &Body, f: Ix, k: f64) -> Result<Flat, BrepError> {
    let unsupported = |m: &str| BrepError::Unsupported(format!("unfold: {m}"));
    let he = |h: Ix| body.half_edges()[h as usize];
    let face_of = |h: Ix| body.loops()[he(h).loop_ix as usize].face;
    let face = &body.faces()[f as usize];
    if face.loop_count > 1 {
        return Err(unsupported("a cut on a cone comes later"));
    }
    let Surface::Cone(c) = face.surface else { return Err(BrepError::Invalid("unfold: not a cone".into())) };
    // Across the sheet: the other cone face sharing no edge with this one (the ends share arcs).
    let near: BTreeSet<Ix> = body.loop_half_edges(face.first_loop).map(|h| face_of(he(h).twin)).collect();
    let other = (0..body.faces().len() as Ix).find_map(|y| match body.faces()[y as usize].surface {
        Surface::Cone(o) if y != f && !near.contains(&y) && o.convex != c.convex => Some(o),
        _ => None,
    });
    let other = other.ok_or_else(|| unsupported("a cone without the face across the sheet"))?;
    let (inner, outer) = if c.convex { (other, c) } else { (c, other) };
    let axis = unit(inner.axis);
    let slope = inner.slope;
    let stretch = libm::sqrt(1.0 + slope * slope);
    // In a half plane through the axis, `z` along it from the inner cone's origin and `r` out.
    let meridian = |p: Vec3| {
        let w = p - inner.origin;
        let z = w.dot(axis);
        let across = w - axis * z;
        (z, across.dot(across).sqrt())
    };
    let t = (outer.radius + outer.slope * (inner.origin - outer.origin).dot(axis) - inner.radius).abs() / stretch;
    // The neutral layer's radius at `z = 0`, and where it reaches the axis.
    let r0 = inner.radius + k * t * stretch;
    let apex = -r0 / slope;
    let rho = |p: Vec3| {
        let (z, r) = meridian(p);
        ((z - apex) + slope * r).abs() / stretch
    };
    let sine = slope.abs() / stretch;
    // Angles about the axis along the outline: arcs turn, lines (along the cone, across its ends'
    // thickness at a seam) do not.
    let loop_edges: Vec<Ix> = body.loop_half_edges(face.first_loop).collect();
    let mut theta = Vec::with_capacity(loop_edges.len() + 1);
    let mut at = 0.0;
    for &h in &loop_edges {
        theta.push(at);
        let e = &body.edges()[he(h).edge as usize];
        if let Some(Curve::Arc(arc)) = body.edge_curve(e).map(|cv| if e.half == h { cv } else { cv.reversed() }) {
            let (u, v) = (body.point(he(h).origin), body.point(he(body.next(h)).origin));
            at += arc.sweep(u, v) * if arc.axis.dot(axis) > 0.0 { 1.0 } else { -1.0 };
        }
    }
    let (lo, hi) = theta.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), &a| (lo.min(a), hi.max(a)));
    // Seen from the face's side the blank is not mirrored: X and Y turn as the face's angle and
    // its distance from the apex do, seen from where its normal points.
    let p0 = body.point(he(loop_edges[0]).origin);
    let radial = {
        let w = p0 - inner.origin;
        unit(w - axis * w.dot(axis))
    };
    let (z0, r0p) = meridian(p0);
    let out = (axis + radial * slope) * if (z0 - apex) + slope * r0p > 0.0 { 1.0 } else { -1.0 };
    let sigma = if axis.cross(radial).cross(out).dot(face.surface.normal_at(p0)) > 0.0 { -1.0 } else { 1.0 };
    let psi0 = -std::f64::consts::FRAC_PI_2 - sigma * 0.5 * (lo + hi) * sine;
    let place = |p: Vec3, th: f64| {
        let (s, cs) = libm::sincos(psi0 + sigma * th * sine);
        let d = rho(p);
        Vec2::new(d * cs, d * s)
    };
    let o = Vec2::new(0.0, 0.0);
    let n = loop_edges.len();
    let mut pieces = Vec::with_capacity(n);
    let ids = loop_edges.iter().map(|&h| body.faces()[face_of(he(h).twin) as usize].id).collect();
    for (i, &h) in loop_edges.iter().enumerate() {
        let (a, b) =
            (place(body.point(he(h).origin), theta[i]), place(body.point(he(body.next(h)).origin), theta.get(i + 1).copied().unwrap_or(0.0)));
        let turn = theta.get(i + 1).copied().unwrap_or(0.0) - theta[i];
        pieces.push(if turn == 0.0 { FlatPiece::Line(a, b) } else { arc_piece(o, a, b, sigma * turn > 0.0) });
    }
    // The box: the corners, and the arcs' points farthest along X and Y.
    let (mut lo, mut hi) = (Vec2::new(f64::INFINITY, f64::INFINITY), Vec2::new(f64::NEG_INFINITY, f64::NEG_INFINITY));
    let mut grow = |p: Vec2| {
        (lo, hi) = (Vec2::new(lo.x.min(p.x), lo.y.min(p.y)), Vec2::new(hi.x.max(p.x), hi.y.max(p.y)));
    };
    for p in &pieces {
        match *p {
            FlatPiece::Line(a, b) => [a, b].into_iter().for_each(&mut grow),
            FlatPiece::Polyline(ref pts) => pts.iter().copied().for_each(&mut grow),
            FlatPiece::Spline { ref control_points, .. } => control_points.iter().copied().for_each(&mut grow),
            FlatPiece::Arc { center, radius, start, end } => {
                let span = (end - start).rem_euclid(TAU);
                let extremes = (0..4).map(|q| f64::from(q) * std::f64::consts::FRAC_PI_2).filter(|&a| (a - start).rem_euclid(TAU) <= span);
                for a in [start, end].into_iter().chain(extremes) {
                    let (sn, cs) = libm::sincos(a);
                    grow(Vec2::new(center.x + radius * cs, center.y + radius * sn));
                }
            }
            FlatPiece::Circle { .. } => {}
        }
    }
    let pieces: Vec<FlatPiece> = pieces.iter().map(|p| p.shifted(lo)).collect();
    let outer = (0..pieces.len(), Vec::new());
    Ok(Flat { k_factor: k, ..Flat::new(pieces, ids, Vec2::new(hi.x - lo.x, hi.y - lo.y), Vec::new(), Vec::new(), outer, None) })
}

impl Flat {
    /// A blank of `pieces` named `ids`, its `size` and bend lines, the `outer` pieces its outline
    /// with their ends, and `home`, the face it is laid from with the sketch frame on it; hashed by what the DXF
    /// holds.
    pub(crate) fn new(
        pieces: Vec<FlatPiece>,
        ids: Vec<TopoId>,
        size: Vec2,
        bends: Vec<[Vec2; 2]>,
        bend_ids: Vec<TopoId>,
        (outer, ends): (Range<usize>, Vec<[Vec2; 2]>),
        home: Option<(TopoId, [Vec3; 4])>,
    ) -> Self {
        debug_assert!(unique(&ids) && unique(&bend_ids), "two lines of a blank with one name");
        let hash = flat_hash(&pieces, &[]);
        Self {
            pieces,
            ids,
            size,
            bends,
            bend_centers: Vec::new(),
            bend_curves: Vec::new(),
            bend_curve_directions: Vec::new(),
            bend_curve_refs: Vec::new(),
            bend_ids,
            outer,
            ends,
            frame: home.map(|h| h.1),
            home: home.map(|h| h.0),
            k_factor: 0.5,
            overlaps: Vec::new(),
            hash,
            planes: Vec::new(),
            plane_faces: Vec::new(),
        }
    }

    /// Bend guides by stable ID with their exact endpoints, as in the flat sketch.
    pub fn bend_geometry(&self) -> impl Iterator<Item = (TopoId, FlatPiece, [Vec2; 2])> + '_ {
        let lines = self.bends.iter().zip(&self.bend_ids).map(|(&ends, &id)| (id, FlatPiece::Line(ends[0], ends[1]), ends));
        lines.chain(self.bend_curves.iter().zip(&self.bend_curve_refs).map(|(piece, &(id, ends))| (id, piece.clone(), ends)))
    }

    /// Stable model reference of a bend center guide, when it has one.
    pub fn bend_curve_id(&self, index: usize) -> Option<TopoId> {
        self.bend_curve_refs.get(index).map(|&(id, _)| id)
    }

    /// Replace the bend center guides, updating the hash of the exported geometry.
    #[must_use]
    pub fn with_bend_curves(mut self, bend_curves: Vec<FlatPiece>) -> Self {
        if !self.bend_curves.is_empty() || !bend_curves.is_empty() {
            self.hash = flat_hash(&self.pieces, &bend_curves);
        }
        self.bend_curves = bend_curves;
        self
    }
}

/// Preserve the outline's encoding and mark the start of the BEND layer when one is exported.
fn flat_hash(pieces: &[FlatPiece], bend_curves: &[FlatPiece]) -> [u8; 32] {
    let mut bytes = Vec::with_capacity((pieces.len() + bend_curves.len()) * 41);
    for (layer, pieces) in [pieces, bend_curves].into_iter().enumerate() {
        if layer == 1 && !pieces.is_empty() {
            bytes.push(4);
        }
        for p in pieces {
            let (tag, v): (u8, [f64; 5]) = match *p {
                FlatPiece::Line(a, b) => (0, [a.x, a.y, b.x, b.y, 0.0]),
                FlatPiece::Arc { center, radius, start, end } => (1, [center.x, center.y, radius, start, end]),
                FlatPiece::Circle { center, radius } => (2, [center.x, center.y, radius, 0.0, 0.0]),
                FlatPiece::Polyline(ref pts) => {
                    bytes.push(3);
                    bytes.extend((pts.len() as u64).to_le_bytes());
                    bytes.extend(pts.iter().flat_map(|q| [q.x, q.y]).flat_map(|x| x.to_bits().to_le_bytes()));
                    continue;
                }
                FlatPiece::Spline { degree, ref control_points, ref knots } => {
                    bytes.push(5);
                    bytes.push(degree);
                    bytes.extend((control_points.len() as u64).to_le_bytes());
                    bytes.extend(control_points.iter().flat_map(|q| [q.x, q.y]).flat_map(|x| x.to_bits().to_le_bytes()));
                    bytes.extend((knots.len() as u64).to_le_bytes());
                    bytes.extend(knots.iter().flat_map(|x| x.to_bits().to_le_bytes()));
                    continue;
                }
            };
            bytes.push(tag);
            bytes.extend(v.iter().flat_map(|x| x.to_bits().to_le_bytes()));
        }
    }
    *blake3::hash(&bytes).as_bytes()
}

/// The pieces of a closed run of the outline, each with where it starts and the face beside it,
/// as the blank has them: a run of lines along one face of the body (a cap, an end) is one line,
/// and so are the pieces of one curve of a cut across bend lines (see [`next_piece`]); such a
/// curve's arcs all round are one circle. Each is named by [`run_name`] of the faces beside it.
fn joined(body: &Body, mut cycle: Vec<(FlatPiece, Vec2, Ix)>, out: &mut Vec<(FlatPiece, TopoId, [Vec2; 2])>) {
    let id = |x: Ix| body.faces()[x as usize].id;
    let n = cycle.len();
    let first = out.len();
    let whole = circle(cycle.iter().map(|(piece, ..)| piece));
    // Either way round: the sketch's side runs its outline against the profile.
    let linked = |a: Ix, b: Ix| next_piece(id(a)) == id(b) || next_piece(id(b)) == id(a);
    // A curve across bend lines starts the run, not a piece of it.
    if let Some(first) = (0..n).find(|&i| linked(cycle[(i + n - 1) % n].2, cycle[i].2) && !linked(cycle[(i + n - 2) % n].2, cycle[(i + n - 1) % n].2))
    {
        cycle.rotate_left((first + n - 1) % n);
    }
    // Whether piece `b` goes on the run piece `a` is in, the run begun beside face `run`.
    let goes_on = |run: Ix, a: Ix, (p, q): (&FlatPiece, &FlatPiece), b: Ix| {
        let line = matches!((p, q), (FlatPiece::Line(..), FlatPiece::Line(..)));
        let arc = matches!((p, q), (FlatPiece::Arc { .. }, FlatPiece::Arc { .. }));
        (line && b == run) || ((line || arc) && linked(a, b))
    };
    // Nor does the run the cycle happens to start in the middle of.
    if goes_on(cycle[n - 1].2, cycle[n - 1].2, (&cycle[n - 1].0, &cycle[0].0), cycle[0].2)
        && let Some(first) = (1..n).find(|&i| !goes_on(cycle[i - 1].2, cycle[i - 1].2, (&cycle[i - 1].0, &cycle[i].0), cycle[i].2))
    {
        cycle.rotate_left(first);
    }
    let mut k = 0;
    while k < n {
        let (p, from, beside) = cycle[k].clone();
        let mut last = k;
        while last + 1 < n && goes_on(beside, cycle[last].2, (&p, &cycle[last + 1].0), cycle[last + 1].2) {
            last += 1;
        }
        let to = cycle.get(last + 1).map_or(cycle[0].1, |e| e.1);
        let name = run_name(cycle[k..=last].iter().map(|e| id(e.2)));
        // An arc starts at `from` if it turns counterclockwise from there (as `arc_piece` laid it).
        let ccw = |center: Vec2, start: f64| libm::atan2(from.y - center.y, from.x - center.x) == start;
        let ends = match p {
            FlatPiece::Arc { center, start, .. } if !ccw(center, start) => [to, from],
            _ => [from, to],
        };
        let piece = match p {
            _ if last == k => p,
            FlatPiece::Line(..) => FlatPiece::Line(from, to),
            FlatPiece::Arc { center, radius, .. } if k == 0 && last == n - 1 => FlatPiece::Circle { center, radius },
            FlatPiece::Arc { center, start, .. } => arc_piece(center, from, to, ccw(center, start)),
            FlatPiece::Circle { .. } | FlatPiece::Polyline(_) | FlatPiece::Spline { .. } => p,
        };
        out.push((piece, name, ends));
        k = last + 1;
    }
    if out.len() > first + 1
        && let Some(whole) = whole
    {
        let name = run_name(cycle.iter().map(|(.., wall)| id(*wall)));
        out.truncate(first);
        out.push((whole, name, [cycle[0].1; 2]));
    }
}

/// The name of a line of a blank made of pieces beside faces `walls`: a first piece of a curve
/// (one no other piece goes on from, [`next_piece`]), the least such (both halves of a punched
/// circle are first), so that either side, walked either way, names it alike.
fn run_name(walls: impl Iterator<Item = TopoId> + Clone) -> TopoId {
    let first = walls.clone().filter(|w| !walls.clone().any(|v| next_piece(v) == *w)).min();
    first.or_else(|| walls.min()).unwrap_or_else(|| TopoId::derive("flat.empty").finish())
}

/// Whether no name is given twice.
fn unique(ids: &[TopoId]) -> bool {
    let mut v = ids.to_vec();
    v.sort_unstable();
    v.windows(2).all(|w| w[0] != w[1])
}

/// An arc around `center` from `from` to `to`, turning counterclockwise if `ccw`.
pub(crate) fn arc_piece(center: Vec2, from: Vec2, to: Vec2, ccw: bool) -> FlatPiece {
    let (a, b) = if ccw { (from, to) } else { (to, from) };
    let angle = |p: Vec2| libm::atan2(p.y - center.y, p.x - center.x);
    FlatPiece::Arc { center, radius: libm::hypot(a.x - center.x, a.y - center.y), start: angle(a), end: angle(b) }
}

fn unit(v: Vec3) -> Vec3 {
    v * (1.0 / v.dot(v).sqrt())
}

/// The mean of the vertices of face `x`'s outline.
fn centroid(body: &Body, x: Ix) -> Vec3 {
    let l = body.faces()[x as usize].first_loop;
    let n = body.loops()[l as usize].len as f64;
    body.loop_points(l).fold(Vec3::ZERO, |s, p| s + p) * (1.0 / n)
}

/// The circle a loop of arcs about one centre is: a hole cut by a circle, one punch.
fn hole_circle<'a>(mut pieces: impl Iterator<Item = &'a FlatPiece>) -> Option<FlatPiece> {
    let &FlatPiece::Arc { center, radius, .. } = pieces.next()? else { return None };
    pieces.all(|p| matches!(*p, FlatPiece::Arc { center: c, .. } if c == center)).then_some(FlatPiece::Circle { center, radius })
}

/// A closed contour of arcs on the same circle. Laying its pieces from different faces can
/// move their centers and radii by the rounding of the rigid or cylindrical maps.
pub(crate) fn circle<'a>(mut pieces: impl Iterator<Item = &'a FlatPiece>) -> Option<FlatPiece> {
    use std::f64::consts::TAU;

    let &FlatPiece::Arc { center, radius, start, end } = pieces.next()? else { return None };
    let scale = radius.max(center.x.abs()).max(center.y.abs());
    let sweep = pieces.try_fold((end - start).rem_euclid(TAU), |sum, piece| {
        let &FlatPiece::Arc { center: c, radius: r, start, end } = piece else { return None };
        let same = [c.x - center.x, c.y - center.y, r - radius].into_iter().all(|d| crate::sketch::within_rounding(d, scale));
        same.then(|| sum + (end - start).rem_euclid(TAU))
    })?;
    crate::sketch::within_rounding(sweep - TAU, TAU).then_some(FlatPiece::Circle { center, radius })
}

impl Flat {
    /// How many lines, arcs and circles the blank has.
    pub fn counts(&self) -> [usize; 3] {
        let mut n = [0; 3];
        for p in &self.pieces {
            match p {
                FlatPiece::Line(..) => n[0] += 1,
                FlatPiece::Arc { .. } => n[1] += 1,
                FlatPiece::Circle { .. } => n[2] += 1,
                FlatPiece::Polyline(_) | FlatPiece::Spline { .. } => {}
            }
        }
        n
    }

    /// How many exported pieces are polylines: curves with no exact DXF entity, written only when
    /// the engineer agrees (D147, D211).
    pub fn polylines(&self) -> usize {
        self.pieces.iter().chain(&self.bend_curves).filter(|p| matches!(p, FlatPiece::Polyline(_))).count()
    }

    /// The blank as DXF R2000 (AC1015, D211): lines, arcs, circles, splines and lightweight polylines in
    /// millimetres, cuts on layer 0 and bend center guides on BEND. The other sections (tables, blocks,
    /// objects) are a fixed file made by ezdxf (`dxf2000.dxf`); the entities go into its model
    /// space with handles after the file's own, and its handle seed follows them.
    pub fn dxf(&self) -> String {
        dxf_from_pieces(&self.pieces, &self.bend_curves)
    }
}

/// Write `cuts` (layer `0`) and optional `bend_curves` (layer `BEND`) as DXF R2000 (AC1015).
pub fn dxf_from_pieces(cuts: &[FlatPiece], bend_curves: &[FlatPiece]) -> String {
    dxf_from_layers(cuts, &[("BEND", 7, bend_curves)])
}

/// Write `cuts` (layer `0`) and optional named extra layers (`(name, ACI color, pieces)`) as DXF R2000.
pub fn dxf_from_layers(cuts: &[FlatPiece], extra_layers: &[(&str, u16, &[FlatPiece])]) -> String {
    const TEMPLATE: &str = include_str!("dxf2000.dxf");
    const SEED: &str = "$HANDSEED\n  5\n32\n";
    const ENTITIES: &str = "ENTITIES\n  0\nENDSEC\n";
    const LAYER_TABLE: &str = "LAYER\n  5\n1\n330\n0\n100\nAcDbSymbolTable\n 70\n2\n";
    // The template's handle seed, and its model space's block record.
    const FIRST: u32 = 0x32;
    const MODEL_SPACE: &str = "17";
    // Writing to a `String` cannot fail.
    fn put(s: &mut String, code: u32, value: impl std::fmt::Display) {
        let _ = writeln!(s, "{code:>3}\n{value}");
    }
    // Coordinates as shortest round-trip decimals, always with a point.
    fn num(s: &mut String, code: u32, x: f64) {
        let _ = writeln!(s, "{code:>3}\n{x:?}");
    }
    let active_extra: Vec<(&str, u16, &[FlatPiece])> = extra_layers.iter().copied().filter(|(_, _, pcs)| !pcs.is_empty()).collect();
    let total_pieces = cuts.len() + active_extra.iter().map(|(_, _, p)| p.len()).sum::<usize>();
    let mut s = String::with_capacity(total_pieces * 160 + 200);
    let mut handle = FIRST;
    let extra_table = (!active_extra.is_empty()).then(|| {
        let new_count = 2 + active_extra.len();
        let mut table = LAYER_TABLE.replacen(" 70\n2\n", &format!(" 70\n{new_count}\n"), 1);
        for &(layer_name, color, _) in &active_extra {
            put(&mut table, 0, "LAYER");
            put(&mut table, 5, format_args!("{handle:X}"));
            put(&mut table, 330, "1");
            put(&mut table, 100, "AcDbSymbolTableRecord");
            put(&mut table, 100, "AcDbLayerTableRecord");
            put(&mut table, 2, layer_name);
            put(&mut table, 70, 0);
            put(&mut table, 62, color);
            put(&mut table, 6, "Continuous");
            put(&mut table, 370, -3);
            put(&mut table, 390, "13");
            handle += 1;
        }
        table
    });
    let all_entities = cuts.iter().map(|p| ("0", p)).chain(active_extra.iter().flat_map(|&(lname, _, pcs)| pcs.iter().map(move |p| (lname, p))));
    for (layer, p) in all_entities {
        let (kind, class) = match p {
            FlatPiece::Line(..) => ("LINE", "AcDbLine"),
            FlatPiece::Arc { .. } | FlatPiece::Circle { .. } => (if matches!(p, FlatPiece::Arc { .. }) { "ARC" } else { "CIRCLE" }, "AcDbCircle"),
            FlatPiece::Spline { .. } => ("SPLINE", "AcDbSpline"),
            FlatPiece::Polyline(_) => ("LWPOLYLINE", "AcDbPolyline"),
        };
        put(&mut s, 0, kind);
        put(&mut s, 5, format_args!("{handle:X}"));
        put(&mut s, 330, MODEL_SPACE);
        put(&mut s, 100, "AcDbEntity");
        put(&mut s, 8, layer);
        put(&mut s, 100, class);
        handle += 1;
        match p {
            FlatPiece::Line(a, b) => {
                for (c, v) in [(10, a.x), (20, a.y), (30, 0.0), (11, b.x), (21, b.y), (31, 0.0)] {
                    num(&mut s, c, v);
                }
            }
            FlatPiece::Circle { center, radius } | FlatPiece::Arc { center, radius, .. } => {
                for (c, v) in [(10, center.x), (20, center.y), (30, 0.0), (40, *radius)] {
                    num(&mut s, c, v);
                }
                if let FlatPiece::Arc { start, end, .. } = p {
                    put(&mut s, 100, "AcDbArc");
                    num(&mut s, 50, start.to_degrees().rem_euclid(360.0));
                    num(&mut s, 51, end.to_degrees().rem_euclid(360.0));
                }
            }
            FlatPiece::Spline { degree, control_points, knots } => {
                num(&mut s, 210, 0.0);
                num(&mut s, 220, 0.0);
                num(&mut s, 230, 1.0);
                put(&mut s, 70, 8); // planar
                put(&mut s, 71, *degree);
                put(&mut s, 72, knots.len());
                put(&mut s, 73, control_points.len());
                put(&mut s, 74, 0);
                num(&mut s, 42, 1e-7);
                num(&mut s, 43, 1e-7);
                for &k in knots {
                    num(&mut s, 40, k);
                }
                for q in control_points {
                    num(&mut s, 10, q.x);
                    num(&mut s, 20, q.y);
                    num(&mut s, 30, 0.0);
                }
            }
            FlatPiece::Polyline(pts) => {
                put(&mut s, 90, pts.len());
                put(&mut s, 70, 0);
                for q in pts {
                    num(&mut s, 10, q.x);
                    num(&mut s, 20, q.y);
                }
            }
        }
    }
    let dxf = TEMPLATE.replacen(SEED, &format!("$HANDSEED\n  5\n{handle:X}\n"), 1).replacen(ENTITIES, &format!("ENTITIES\n{s}  0\nENDSEC\n"), 1);
    match extra_table {
        Some(table) => dxf.replacen(LAYER_TABLE, &table, 1),
        None => dxf,
    }
}

/// How font Bezier curves are written in DXF.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DxfCurveMode {
    /// Exact DXF `SPLINE` entities (degree 2 / 3).
    #[default]
    Spline,
    /// Smooth circular `ARC` + `LINE` approximation (laser-friendly).
    Arc,
    /// Straight `LINE` segment approximation (universal CAM fallback).
    Polyline,
}

/// Options controlling sketch DXF export (cutting with bridges, engraving with hatch, curve type).
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub struct SketchDxfOptions {
    /// Export text with stencil bridges on layer `0` (cutting).
    pub with_bridges: bool,
    /// Export text without bridges + scanline hatch fill on layer `ENGRAVE`.
    pub engrave_hatch: bool,
    /// Hatch line spacing in millimetres (default `0.3`).
    pub hatch_step: f64,
    /// Hatch line angle in degrees (default `45.0`).
    pub hatch_angle: f64,
    /// How font Bezier curves are represented (`spline`, `arc`, `polyline`).
    pub curves: DxfCurveMode,
    /// Approximation tolerance in millimetres for `arc` and `polyline` modes (default `0.01`).
    pub tolerance: f64,
}

impl Default for SketchDxfOptions {
    fn default() -> Self {
        Self { with_bridges: true, engrave_hatch: false, hatch_step: 0.3, hatch_angle: 45.0, curves: DxfCurveMode::Spline, tolerance: 0.01 }
    }
}

/// Exported DXF of a 2D sketch (non-construction geometry + text outlines / engraving hatch).
#[derive(Clone, Debug)]
pub struct SketchDxf {
    pub dxf: String,
    pub pieces: usize,
    pub splines: usize,
    pub warnings: Vec<String>,
}

fn point_line_dist(p: Vec2, a: Vec2, b: Vec2) -> f64 {
    let dx = b.x - a.x;
    let dy = b.y - a.y;
    let len = libm::hypot(dx, dy);
    if len < 1e-12 {
        return libm::hypot(p.x - a.x, p.y - a.y);
    }
    ((p.x - a.x) * dy - (p.y - a.y) * dx).abs() / len
}

fn seg_flatness(seg: datum_sketch::CurveSeg) -> f64 {
    match seg {
        datum_sketch::CurveSeg::Line(..) => 0.0,
        datum_sketch::CurveSeg::Quad(a, c, b) => point_line_dist(c, a, b),
        datum_sketch::CurveSeg::Cubic(a, c1, c2, b) => point_line_dist(c1, a, b).max(point_line_dist(c2, a, b)),
    }
}

fn approx_polyline(seg: datum_sketch::CurveSeg, tol: f64, depth: u8, out: &mut Vec<FlatPiece>) {
    if depth >= 10 || seg_flatness(seg) <= tol || seg.approx_len() < 1e-4 {
        out.push(FlatPiece::Line(seg.start(), seg.end()));
        return;
    }
    let (l, r) = seg.split_at(0.5);
    approx_polyline(l, tol, depth + 1, out);
    approx_polyline(r, tol, depth + 1, out);
}

fn circumcircle(a: Vec2, m: Vec2, b: Vec2) -> Option<(Vec2, f64, bool)> {
    let ax = a.x;
    let ay = a.y;
    let bx = m.x;
    let by = m.y;
    let cx = b.x;
    let cy = b.y;
    let d = 2.0 * (ax * (by - cy) + bx * (cy - ay) + cx * (ay - by));
    if d.abs() < 1e-10 {
        return None;
    }
    let a2 = ax * ax + ay * ay;
    let b2 = bx * bx + by * by;
    let c2 = cx * cx + cy * cy;
    let ux = (a2 * (by - cy) + b2 * (cy - ay) + c2 * (ay - by)) / d;
    let uy = (a2 * (cx - bx) + b2 * (ax - cx) + c2 * (bx - ax)) / d;
    let center = Vec2::new(ux, uy);
    let r = libm::hypot(ax - ux, ay - uy);
    if !r.is_finite() || !(1e-4..=1e4).contains(&r) {
        return None;
    }
    let ccw = (bx - ax) * (cy - ay) - (by - ay) * (cx - ax) > 0.0;
    Some((center, r, ccw))
}

fn approx_arcs(seg: datum_sketch::CurveSeg, tol: f64, depth: u8, out: &mut Vec<FlatPiece>) {
    let a = seg.start();
    let b = seg.end();
    if seg_flatness(seg) <= tol || seg.approx_len() < 1e-4 {
        out.push(FlatPiece::Line(a, b));
        return;
    }
    let m = seg.eval(0.5);
    if let Some((center, radius, ccw)) = circumcircle(a, m, b) {
        let err = [0.25, 0.75]
            .iter()
            .map(|&t| {
                let p = seg.eval(t);
                (libm::hypot(p.x - center.x, p.y - center.y) - radius).abs()
            })
            .fold(0.0_f64, f64::max);
        if err <= tol {
            let (p_start, p_end) = if ccw { (a, b) } else { (b, a) };
            let start = libm::atan2(p_start.y - center.y, p_start.x - center.x);
            let end = libm::atan2(p_end.y - center.y, p_end.x - center.x);
            out.push(FlatPiece::Arc { center, radius, start, end });
            return;
        }
    }
    if depth >= 8 {
        out.push(FlatPiece::Line(a, b));
        return;
    }
    let (l, r) = seg.split_at(0.5);
    approx_arcs(l, tol, depth + 1, out);
    approx_arcs(r, tol, depth + 1, out);
}

fn push_curve_seg(seg: datum_sketch::CurveSeg, mode: DxfCurveMode, tol: f64, out: &mut Vec<FlatPiece>, splines: &mut usize) {
    match seg {
        datum_sketch::CurveSeg::Line(a, b) => out.push(FlatPiece::Line(a, b)),
        datum_sketch::CurveSeg::Quad(p0, p1, p2) => match mode {
            DxfCurveMode::Spline => {
                *splines += 1;
                out.push(FlatPiece::Spline { degree: 2, control_points: vec![p0, p1, p2], knots: vec![0.0, 0.0, 0.0, 1.0, 1.0, 1.0] });
            }
            DxfCurveMode::Arc => approx_arcs(seg, tol, 0, out),
            DxfCurveMode::Polyline => approx_polyline(seg, tol, 0, out),
        },
        datum_sketch::CurveSeg::Cubic(p0, p1, p2, p3) => match mode {
            DxfCurveMode::Spline => {
                *splines += 1;
                out.push(FlatPiece::Spline { degree: 3, control_points: vec![p0, p1, p2, p3], knots: vec![0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0] });
            }
            DxfCurveMode::Arc => approx_arcs(seg, tol, 0, out),
            DxfCurveMode::Polyline => approx_polyline(seg, tol, 0, out),
        },
    }
}

/// Convert a solved `datum_sketch::Sketch` into DXF R2000 with default options
/// (bridged text with exact splines).
pub fn sketch_dxf(sketch: &datum_sketch::Sketch) -> Result<SketchDxf, String> {
    sketch_dxf_with(sketch, &SketchDxfOptions::default())
}

/// Convert a solved `datum_sketch::Sketch` into DXF R2000 with explicit export options.
pub fn sketch_dxf_with(sketch: &datum_sketch::Sketch, opts: &SketchDxfOptions) -> Result<SketchDxf, String> {
    let solved = datum_sketch::solve(sketch).map_err(|e| format!("sketch failed to solve: {e}"))?;
    let mut pieces: Vec<FlatPiece> = Vec::new();
    let mut engrave: Vec<FlatPiece> = Vec::new();
    let mut splines = 0usize;
    let mut warnings = Vec::new();
    let tol = opts.tolerance.clamp(1e-4, 1.0);

    for line in sketch.lines.values() {
        if line.construction {
            continue;
        }
        let Some(&a) = solved.points.get(&line.from) else { continue };
        let Some(&b) = solved.points.get(&line.to) else { continue };
        pieces.push(FlatPiece::Line(a, b));
    }

    for arc in sketch.arcs.values() {
        if arc.construction {
            continue;
        }
        let Some(&center) = solved.points.get(&arc.center) else { continue };
        let Some(&from) = solved.points.get(&arc.from) else { continue };
        let Some(&to) = solved.points.get(&arc.to) else { continue };
        let radius = libm::hypot(from.x - center.x, from.y - center.y);
        let start = libm::atan2(from.y - center.y, from.x - center.x);
        let end = libm::atan2(to.y - center.y, to.x - center.x);
        pieces.push(FlatPiece::Arc { center, radius, start, end });
    }

    for circle in sketch.circles.values() {
        if circle.construction {
            continue;
        }
        let Some(&center) = solved.points.get(&circle.center) else { continue };
        let radius = if let Some(through) = &circle.through {
            let Some(&p) = solved.points.get(through) else { continue };
            libm::hypot(p.x - center.x, p.y - center.y)
        } else {
            let Some(d) = circle.diameter.value() else { continue };
            0.5 * d
        };
        if radius > 0.0 {
            pieces.push(FlatPiece::Circle { center, radius });
        }
    }

    for (name, text) in &sketch.texts {
        let Some(&anchor) = solved.points.get(&text.at) else {
            return Err(format!("text `{name}` references unknown point `{}`", text.at));
        };
        if opts.with_bridges {
            let out = datum_sketch::text::text_outlines_with_options(text, anchor, true).map_err(|e| format!("text `{name}`: {e}"))?;
            warnings.extend(out.warnings);
            for lp in out.loops {
                for seg in lp {
                    push_curve_seg(seg, opts.curves, tol, &mut pieces, &mut splines);
                }
            }
        }
        if opts.engrave_hatch {
            let out = datum_sketch::text::text_outlines_with_options(text, anchor, false).map_err(|e| format!("text `{name}`: {e}"))?;
            for (a, b) in datum_sketch::text::hatch_loops(&out.loops, opts.hatch_step, opts.hatch_angle) {
                engrave.push(FlatPiece::Line(a, b));
            }
            for lp in out.loops {
                for seg in lp {
                    push_curve_seg(seg, opts.curves, tol, &mut engrave, &mut splines);
                }
            }
        }
    }

    let dxf = dxf_from_layers(&pieces, &[("ENGRAVE", 1, &engrave)]);
    Ok(SketchDxf { dxf, pieces: pieces.len() + engrave.len(), splines, warnings })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic)]

    use super::{Flat, FlatPiece, StampCut, Surface, TopoId, Vec2, Vec3, arc_piece, unfold};
    use crate::Op;
    use serde_json::json;

    #[test]
    fn straight_and_curved_bend_guides_export_on_a_registered_layer() {
        let point = Vec2::new;
        let cut = FlatPiece::Line(point(0.0, 0.0), point(10.0, 0.0));
        let flat = Flat::new(vec![cut], vec![TopoId(1)], point(10.0, 10.0), vec![], vec![], (0..1, vec![]), None);
        let original = flat.dxf();
        let line = FlatPiece::Line(point(0.0, 5.0), point(10.0, 5.0));
        let arc = arc_piece(point(5.0, 5.0), point(10.0, 5.0), point(5.0, 10.0), true);
        let with_guides = flat.clone().with_bend_curves(vec![line.clone(), arc]);
        let dxf = with_guides.dxf();
        let (tables, entities) = dxf.split_once("\nENTITIES\n").unwrap();
        assert!(!original.contains("\nBEND\n"));
        assert!(tables.contains("AcDbLayerTableRecord\n  2\nBEND\n"));
        assert!(tables.contains("$HANDSEED\n  5\n36\n"));
        let lines: Vec<_> = entities.lines().map(str::trim).collect();
        let entity =
            |kind, handle, layer| lines.windows(10).any(|window| window == ["0", kind, "5", handle, "330", "17", "100", "AcDbEntity", "8", layer]);
        assert!(entity("LINE", "33", "0") && entity("LINE", "34", "BEND") && entity("ARC", "35", "BEND"));
        assert_eq!(with_guides.counts(), flat.counts());
        assert_ne!(with_guides.hash, flat.hash);
        assert_ne!(with_guides.hash, flat.clone().with_bend_curves(vec![line]).hash);
        let restored = with_guides.with_bend_curves(Vec::new());
        assert_eq!(restored.hash, flat.hash);
        assert_eq!(restored.dxf(), original);
    }

    #[test]
    fn stamp_cut_is_laid_from_another_wall_on_either_side() {
        let id = |tag: &str| TopoId::derive(tag).finish();
        let sketch: Op = serde_json::from_value(json!({"op": "sketch", "sketch": {
            "points": {"a": [0, 0], "b": [0, 40], "c": [60, 40]},
            "lines": {"ab": {"from": "a", "to": "b"}, "bc": {"from": "b", "to": "c"}}
        }}))
        .unwrap();
        let sheet: Op = serde_json::from_value(json!({"op": "sheet", "thickness": 2, "radius": 2, "side": "left", "z0": 0, "z1": 30})).unwrap();
        let sketch = sketch.eval(id("sketch"), &[]).unwrap();
        let sheet = sheet.eval(id("sheet"), &[&sketch]).unwrap();
        let body = sheet.body().unwrap();
        let on_plane = |normal: Vec3, offset: f64| {
            body.faces()
                .iter()
                .find(|f| {
                    matches!(f.surface, Surface::Plane(p) if p.normal.cross(normal) == Vec3::ZERO
                    && p.normal.dot(normal) > 0.0 && p.origin.dot(normal) == offset)
                })
                .unwrap_or_else(|| panic!("no face at {offset} along {normal:?}: {:?}", body.faces()))
                .id
        };
        let normal = Vec3::new(1.0, 0.0, 0.0);
        let cut = StampCut {
            faces: [on_plane(normal, 0.0), on_plane(-normal, 2.0)],
            points: vec![Vec3::new(0.0, 10.0, 8.0), Vec3::new(0.0, 20.0, 14.0)],
            normal,
            ids: vec![id("pre-cut")],
            arcs: vec![None],
        };
        let up = Vec3::new(0.0, 1.0, 0.0);
        for face in [on_plane(-up, -40.0), on_plane(up, 42.0)] {
            let flat = unfold(body, &format!("{face:?}"), 0.5).unwrap();
            let stamped = flat.clone().with_stamp_cuts(std::slice::from_ref(&cut)).unwrap();
            assert_eq!(stamped.bends, flat.bends);
            assert_eq!(&stamped.pieces[..flat.pieces.len()], flat.pieces.as_slice());
            let Some(FlatPiece::Line(a, b)) = stamped.pieces.last() else { panic!("expected the pre-cut line") };
            let from_end = |x: f64| x.min(flat.size.x - x);
            assert!((from_end(a.x) - 10.0).abs() < 1e-9 && (from_end(b.x) - 20.0).abs() < 1e-9, "{a:?} {b:?}");
            assert_eq!([a.y, b.y], [8.0, 14.0]);
        }
    }

    #[test]
    fn dxf_spline_entity_format() {
        let p = Vec2::new;
        let spline =
            FlatPiece::Spline { degree: 2, control_points: vec![p(0.0, 0.0), p(5.0, 10.0), p(10.0, 0.0)], knots: vec![0.0, 0.0, 0.0, 1.0, 1.0, 1.0] };
        let dxf = super::dxf_from_pieces(&[FlatPiece::Line(p(0.0, 0.0), p(10.0, 0.0)), spline], &[]);
        assert!(dxf.contains("SPLINE\n"), "missing SPLINE entity");
        assert!(dxf.contains("AcDbSpline\n"), "missing AcDbSpline subclass");
        assert!(dxf.contains(" 71\n2\n"), "missing spline degree 2");
        assert!(dxf.contains(" 72\n6\n"), "missing knot count 6");
        assert!(dxf.contains(" 73\n3\n"), "missing control point count 3");
    }

    #[test]
    fn sketch_dxf_with_bridged_text_exports_splines() {
        let font = if datum_sketch::text::load_font_bytes("Arial").is_ok() {
            "Arial"
        } else if datum_sketch::text::load_font_bytes("GOST2.304-81TypeB-Regular.ttf").is_ok() {
            "GOST2.304-81TypeB-Regular.ttf"
        } else {
            return;
        };
        let mut s = datum_sketch::Sketch::default();
        s.points.insert("p0".into(), Vec2::new(0.0, 0.0));
        s.points.insert("p1".into(), Vec2::new(55.0, 0.0));
        s.points.insert("p2".into(), Vec2::new(55.0, 38.0));
        s.points.insert("p3".into(), Vec2::new(0.0, 38.0));
        s.points.insert("t1".into(), Vec2::new(27.5, 28.0));
        s.points.insert("t2".into(), Vec2::new(27.5, 19.0));
        s.points.insert("t3".into(), Vec2::new(27.5, 10.0));
        for (n, f, t) in [("b", "p0", "p1"), ("r", "p1", "p2"), ("t", "p2", "p3"), ("l", "p3", "p0")] {
            s.lines.insert(n.into(), datum_sketch::Line { from: f.into(), to: t.into(), construction: false });
        }
        for (n, at, txt, h, bw) in
            [("title", "t1", "КОМАНДА ГОДА", 4.5, 1.0), ("year", "t2", "2026", 4.5, 1.0), ("sub", "t3", "Комплекс отелей VALO", 2.8, 0.6)]
        {
            s.texts.insert(
                n.into(),
                datum_sketch::Text {
                    at: at.into(),
                    text: txt.into(),
                    font: font.into(),
                    height: h.into(),
                    angle: 0.0.into(),
                    align: datum_sketch::TextAlign::Center,
                    valign: datum_sketch::TextVAlign::Middle,
                    line_spacing: 1.35.into(),
                    bridge_width: Some(bw.into()),
                    bridge_count: 1,
                },
            );
        }
        let res = super::sketch_dxf(&s).unwrap();
        assert!(res.splines > 0, "expected exact SPLINE entities in DXF");
        assert!(res.dxf.contains("AcDbSpline\n"));
        assert!(res.dxf.contains("AcDbLine\n"));

        // Arc approximation: zero SPLINE entities, contains ARC + LINE.
        let arc_opts = super::SketchDxfOptions { curves: super::DxfCurveMode::Arc, ..Default::default() };
        let res_arc = super::sketch_dxf_with(&s, &arc_opts).unwrap();
        assert_eq!(res_arc.splines, 0, "arc mode must emit no SPLINEs");
        assert!(!res_arc.dxf.contains("AcDbSpline\n"));
        assert!(res_arc.dxf.contains("AcDbArc\n"));

        // Polyline approximation: zero SPLINE and zero ARC entities.
        let poly_opts = super::SketchDxfOptions { curves: super::DxfCurveMode::Polyline, ..Default::default() };
        let res_poly = super::sketch_dxf_with(&s, &poly_opts).unwrap();
        assert_eq!(res_poly.splines, 0, "polyline mode must emit no SPLINEs");
        assert!(!res_poly.dxf.contains("AcDbSpline\n"));
        assert!(!res_poly.dxf.contains("AcDbArc\n"));

        // Engraving hatch without bridges on registered ENGRAVE layer.
        let engrave_opts = super::SketchDxfOptions {
            with_bridges: false,
            engrave_hatch: true,
            hatch_step: 0.4,
            hatch_angle: 45.0,
            curves: super::DxfCurveMode::Arc,
            tolerance: 0.01,
        };
        let res_eng = super::sketch_dxf_with(&s, &engrave_opts).unwrap();
        assert!(res_eng.dxf.contains("AcDbLayerTableRecord\n  2\nENGRAVE\n"));
        assert!(res_eng.dxf.contains("  6\nContinuous\n370\n-3\n390\n13\n"));
        assert!(res_eng.dxf.contains("  8\nENGRAVE\n"));
        assert!(res_eng.pieces > res_arc.pieces, "engraving hatch should add hatch lines");
    }
}
