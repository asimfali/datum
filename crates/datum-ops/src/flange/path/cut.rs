//! Through-cuts from a flat-blank sketch on a [`PathFlange`].

use std::collections::{BTreeMap, BTreeSet};
use std::f64::consts::{FRAC_PI_2, FRAC_PI_6, TAU};

use datum_brep::{
    Arc, Bicubic, Body, BrepError, Cubic, Curve, CurveSpec, Cylinder, FaceSpec, Ix, Plane, ProfileArc, ProfileLoop, Surface, TopoId, Vertex,
    build_with_curves,
};
use datum_math::{Carrier, Vec2, Vec3, crossings};

use super::{FlatCutEdge, FlatCutLoop, PathCut, PathFlange, path_direction, unit};
use crate::Placed;
use crate::sketch::{face_plane, profile_loops};
use crate::unfold::neutral;

const EPS: f64 = 1e-9;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum RegionId {
    Panel,
    Bend(usize),
    Wall(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum SeamId {
    PanelBend(usize),
    BendWall(usize),
    StationBend(usize),
    StationWall(usize),
}

#[derive(Clone, Copy, Debug)]
enum StripGeom {
    Straight { p0: Vec2, tangent: Vec2, outward: Vec2, len: f64 },
    Arc { center: Vec2, r_base: f64, angle0: f64, sweep: f64, ccw: bool, sense: f64 },
}

pub(crate) struct StripLayout {
    pub(crate) r_n: f64,
    pub(crate) allowance: f64,
    pub(crate) width: f64,
    strips: Vec<StripGeom>,
    stations: Vec<(Vec2, Vec2)>,
}

/// Canonical 2D frame `[origin, x, y, normal]` on `face_id` of `body`.
pub(crate) fn canonical_frame(body: &Body, face_id: TopoId) -> Result<[Vec3; 4], BrepError> {
    let plane = face_plane(body, &format!("{face_id:?}"))?;
    let normal = unit(plane.normal);
    let up = Vec3::new(0.0, 0.0, 1.0);
    let y = if normal.cross(up) == Vec3::ZERO { Vec3::new(0.0, 1.0, 0.0) } else { unit(up - normal * up.dot(normal)) };
    let x = y.cross(normal);
    Ok([plane.origin, x, y, normal])
}

fn to_2d(canon: &[Vec3; 4], p: Vec3) -> Vec2 {
    let d = p - canon[0];
    Vec2::new(d.dot(canon[1]), d.dot(canon[2]))
}

fn from_2d(canon: &[Vec3; 4], q: Vec2) -> Vec3 {
    canon[0] + canon[1] * q.x + canon[2] * q.y
}

fn unit2(v: Vec2) -> Vec2 {
    let l = libm::hypot(v.x, v.y);
    Vec2::new(v.x / l, v.y / l)
}

impl StripLayout {
    pub(crate) fn new(flange: &PathFlange, canon: &[Vec3; 4], k: f64) -> Result<Self, BrepError> {
        let body = &*flange.base;
        let face_index =
            body.faces().binary_search_by_key(&flange.face, |f| f.id).map_err(|_| BrepError::LostReference("path flange sheet face".into()))?;
        let half = |h: Ix| body.half_edges()[h as usize];
        let edge = |h: Ix| &body.edges()[half(h).edge as usize];
        let start = body
            .face_loops(face_index as Ix)
            .flat_map(|l| body.loop_half_edges(l))
            .find(|&h| edge(h).id == flange.path[0])
            .ok_or_else(|| BrepError::LostReference("path flange's first edge".into()))?;

        let mut path_hes = Vec::with_capacity(flange.path.len());
        let mut h = start;
        for &id in &flange.path {
            if edge(h).id != id {
                return Err(BrepError::LostReference("path flange boundary order".into()));
            }
            path_hes.push(h);
            h = body.next(h);
        }
        let far_end = h;
        let last = path_hes[path_hes.len() - 1];
        let point = |hx| body.point(half(hx).origin);
        let end_normal = |hx, at_end| unit(path_direction(body, hx, at_end)).cross(canon[3]);
        let stations: Vec<(Vec2, Vec2)> = path_hes
            .iter()
            .enumerate()
            .map(|(i, &hx)| {
                let prev = i.checked_sub(1).map(|j| path_hes[j]);
                let outward = prev
                    .filter(|&before| body.edge_arc(edge(before)).is_some())
                    .map_or_else(|| end_normal(hx, false), |before| end_normal(before, true));
                (to_2d(canon, point(hx)), Vec2::new(outward.dot(canon[1]), outward.dot(canon[2])))
            })
            .chain(std::iter::once((
                to_2d(canon, point(far_end)),
                Vec2::new(end_normal(last, true).dot(canon[1]), end_normal(last, true).dot(canon[2])),
            )))
            .collect();

        let r_n = neutral(flange.radius, flange.radius + flange.thickness, k);
        let allowance = FRAC_PI_2 * r_n;
        let width = allowance + flange.height;

        let mut strips = Vec::with_capacity(path_hes.len());
        for (i, &hx) in path_hes.iter().enumerate() {
            let e = edge(hx);
            let p0 = stations[i].0;
            let p1 = stations[i + 1].0;
            let geom = match body.edge_arc(e) {
                None => {
                    let tangent = unit2(Vec2::new(p1.x - p0.x, p1.y - p0.y));
                    let len = libm::hypot(p1.x - p0.x, p1.y - p0.y);
                    StripGeom::Straight { p0, tangent, outward: stations[i].1, len }
                }
                Some(a) => {
                    let center = to_2d(canon, a.center);
                    let ccw = (a.axis.dot(canon[3]) > 0.0) == (hx == e.half);
                    let radial0 = unit2(Vec2::new(p0.x - center.x, p0.y - center.y));
                    let sense = if stations[i].1.x * radial0.x + stations[i].1.y * radial0.y > 0.0 { 1.0 } else { -1.0 };
                    let angle0 = libm::atan2(p0.y - center.y, p0.x - center.x);
                    let angle1 = libm::atan2(p1.y - center.y, p1.x - center.x);
                    let mut sweep = angle1 - angle0;
                    if ccw {
                        if sweep <= 0.0 {
                            sweep += TAU;
                        }
                    } else if sweep >= 0.0 {
                        sweep -= TAU;
                    }
                    StripGeom::Arc { center, r_base: a.radius, angle0, sweep, ccw, sense }
                }
            };
            strips.push(geom);
        }

        Ok(Self { r_n, allowance, width, strips, stations })
    }

    /// Classify a canonical 2D point into `(RegionId, (u, d))` if it lies in a bend or wall strip,
    /// or `None` if it lies outside all strips (e.g. in `Panel`).
    fn locate_in_strips(&self, q: Vec2) -> Option<(RegionId, Vec2)> {
        for (i, strip) in self.strips.iter().enumerate() {
            match *strip {
                StripGeom::Straight { p0, tangent, outward, len, .. } => {
                    let rel = Vec2::new(q.x - p0.x, q.y - p0.y);
                    let s = rel.x * tangent.x + rel.y * tangent.y;
                    let d = rel.x * outward.x + rel.y * outward.y;
                    if s >= -EPS && s <= len + EPS && d >= -EPS && d <= self.width + EPS {
                        let reg = if d <= self.allowance + EPS { RegionId::Bend(i) } else { RegionId::Wall(i) };
                        return Some((reg, Vec2::new(s, d)));
                    }
                }
                StripGeom::Arc { center, r_base, angle0, sweep, ccw, sense } => {
                    let rel = Vec2::new(q.x - center.x, q.y - center.y);
                    let dist = libm::hypot(rel.x, rel.y);
                    let d = sense * (dist - r_base);
                    if d < -EPS || d > self.width + EPS {
                        continue;
                    }
                    let ang = libm::atan2(rel.y, rel.x);
                    let mut da = ang - angle0;
                    if ccw {
                        da = da.rem_euclid(TAU);
                        if da > sweep + EPS && da < TAU - EPS {
                            continue;
                        }
                        if da >= TAU - EPS {
                            da -= TAU;
                        }
                    } else {
                        da = -((-da).rem_euclid(TAU));
                        if da < sweep - EPS && da > -TAU + EPS {
                            continue;
                        }
                        if da <= -TAU + EPS {
                            da += TAU;
                        }
                    }
                    let reg = if d <= self.allowance + EPS { RegionId::Bend(i) } else { RegionId::Wall(i) };
                    return Some((reg, Vec2::new(da, d)));
                }
            }
        }
        None
    }

    pub(crate) fn remap_point(&self, q: Vec2, target: &Self) -> Vec2 {
        let Some((reg, sd)) = self.locate_in_strips(q) else {
            return q;
        };
        let (strip_ix, d) = match reg {
            RegionId::Bend(i) | RegionId::Wall(i) => (i, sd.y),
            RegionId::Panel => return q,
        };
        if d <= 0.0 {
            return q;
        }
        let new_d = if d <= self.allowance { d * (target.r_n / self.r_n) } else { d - self.allowance + target.allowance };
        match self.strips[strip_ix] {
            StripGeom::Straight { p0, tangent, outward, .. } => {
                let s = sd.x;
                Vec2::new(p0.x + tangent.x * s + outward.x * new_d, p0.y + tangent.y * s + outward.y * new_d)
            }
            StripGeom::Arc { center, r_base, angle0, sense, .. } => {
                let ang = angle0 + sd.x;
                let rad = r_base + sense * new_d;
                Vec2::new(center.x + rad * libm::cos(ang), center.y + rad * libm::sin(ang))
            }
        }
    }

    fn map_point_3d(&self, flange: &PathFlange, canon: &[Vec3; 4], region: RegionId, q: Vec2, r: f64) -> Vec3 {
        let up = if flange.inner_is_selected { canon[3] } else { -canon[3] };
        let base_pt = |q2: Vec2| from_2d(canon, q2);
        match region {
            RegionId::Panel => base_pt(q) - up * (r - flange.radius),
            RegionId::Bend(i) => match self.strips[i] {
                StripGeom::Straight { p0, tangent, outward, .. } => {
                    let rel = Vec2::new(q.x - p0.x, q.y - p0.y);
                    let s = rel.x * tangent.x + rel.y * tangent.y;
                    let d = rel.x * outward.x + rel.y * outward.y;
                    let phi = (d / self.allowance) * FRAC_PI_2;
                    let out3 = canon[1] * outward.x + canon[2] * outward.y;
                    let p_base = base_pt(Vec2::new(p0.x + tangent.x * s, p0.y + tangent.y * s));
                    let (sp, cp) = libm::sincos(phi);
                    p_base + up * flange.radius + out3 * (r * sp) - up * (r * cp)
                }
                StripGeom::Arc { center, r_base, sense, .. } => {
                    let rel = Vec2::new(q.x - center.x, q.y - center.y);
                    let dist = libm::hypot(rel.x, rel.y);
                    let d = sense * (dist - r_base);
                    let phi = (d / self.allowance) * FRAC_PI_2;
                    let radial2 = Vec2::new(rel.x / dist, rel.y / dist);
                    let radial3 = canon[1] * radial2.x + canon[2] * radial2.y;
                    let (sp, cp) = libm::sincos(phi);
                    base_pt(center) + radial3 * (r_base + sense * r * sp) + up * (flange.radius - r * cp)
                }
            },
            RegionId::Wall(i) => match self.strips[i] {
                StripGeom::Straight { p0, tangent, outward, .. } => {
                    let rel = Vec2::new(q.x - p0.x, q.y - p0.y);
                    let s = rel.x * tangent.x + rel.y * tangent.y;
                    let d = rel.x * outward.x + rel.y * outward.y;
                    let h = d - self.allowance;
                    let out3 = canon[1] * outward.x + canon[2] * outward.y;
                    let p_base = base_pt(Vec2::new(p0.x + tangent.x * s, p0.y + tangent.y * s));
                    p_base + out3 * r + up * (flange.radius + h)
                }
                StripGeom::Arc { center, r_base, sense, .. } => {
                    let rel = Vec2::new(q.x - center.x, q.y - center.y);
                    let dist = libm::hypot(rel.x, rel.y);
                    let d = sense * (dist - r_base);
                    let h = d - self.allowance;
                    let radial2 = Vec2::new(rel.x / dist, rel.y / dist);
                    let radial3 = canon[1] * radial2.x + canon[2] * radial2.y;
                    base_pt(center) + radial3 * (r_base + sense * r) + up * (flange.radius + h)
                }
            },
        }
    }

    fn map_deriv_3d(&self, flange: &PathFlange, canon: &[Vec3; 4], region: RegionId, q: Vec2, dq: Vec2, r: f64) -> Vec3 {
        let up = if flange.inner_is_selected { canon[3] } else { -canon[3] };
        match region {
            RegionId::Panel => canon[1] * dq.x + canon[2] * dq.y,
            RegionId::Bend(i) => match self.strips[i] {
                StripGeom::Straight { tangent, outward, .. } => {
                    let rel = Vec2::new(q.x - self.stations[i].0.x, q.y - self.stations[i].0.y);
                    let d = rel.x * outward.x + rel.y * outward.y;
                    let ds = dq.x * tangent.x + dq.y * tangent.y;
                    let dd = dq.x * outward.x + dq.y * outward.y;
                    let phi = (d / self.allowance) * FRAC_PI_2;
                    let dphi = (dd / self.allowance) * FRAC_PI_2;
                    let tan3 = canon[1] * tangent.x + canon[2] * tangent.y;
                    let out3 = canon[1] * outward.x + canon[2] * outward.y;
                    let (sp, cp) = libm::sincos(phi);
                    tan3 * ds + (out3 * cp + up * sp) * (r * dphi)
                }
                StripGeom::Arc { center, r_base, sense, .. } => {
                    let rel = Vec2::new(q.x - center.x, q.y - center.y);
                    let dist = libm::hypot(rel.x, rel.y);
                    let radial2 = Vec2::new(rel.x / dist, rel.y / dist);
                    let tangent2 = Vec2::new(-radial2.y, radial2.x);
                    let d = sense * (dist - r_base);
                    let d_dist = dq.x * radial2.x + dq.y * radial2.y;
                    let d_theta = (dq.x * tangent2.x + dq.y * tangent2.y) / dist;
                    let dd = sense * d_dist;
                    let phi = (d / self.allowance) * FRAC_PI_2;
                    let dphi = (dd / self.allowance) * FRAC_PI_2;
                    let radial3 = canon[1] * radial2.x + canon[2] * radial2.y;
                    let tangent3 = canon[1] * tangent2.x + canon[2] * tangent2.y;
                    let (sp, cp) = libm::sincos(phi);
                    tangent3 * (d_theta * (r_base + sense * r * sp)) + (radial3 * (sense * cp) + up * sp) * (r * dphi)
                }
            },
            RegionId::Wall(i) => match self.strips[i] {
                StripGeom::Straight { tangent, outward, .. } => {
                    let ds = dq.x * tangent.x + dq.y * tangent.y;
                    let dd = dq.x * outward.x + dq.y * outward.y;
                    let tan3 = canon[1] * tangent.x + canon[2] * tangent.y;
                    tan3 * ds + up * dd
                }
                StripGeom::Arc { center, r_base, sense, .. } => {
                    let rel = Vec2::new(q.x - center.x, q.y - center.y);
                    let dist = libm::hypot(rel.x, rel.y);
                    let radial2 = Vec2::new(rel.x / dist, rel.y / dist);
                    let tangent2 = Vec2::new(-radial2.y, radial2.x);
                    let d_dist = dq.x * radial2.x + dq.y * radial2.y;
                    let d_theta = (dq.x * tangent2.x + dq.y * tangent2.y) / dist;
                    let dd = sense * d_dist;
                    let tangent3 = canon[1] * tangent2.x + canon[2] * tangent2.y;
                    tangent3 * (d_theta * (r_base + sense * r)) + up * dd
                }
            },
        }
    }
}

pub(crate) fn sample_edge_points(edge: FlatCutEdge, steps: usize) -> Vec<Vec2> {
    (0..=steps).map(|k| eval_edge(edge, k as f64 / steps as f64).0).collect()
}

fn eval_edge(edge: FlatCutEdge, t: f64) -> (Vec2, Vec2) {
    let [a, b] = edge.ends;
    let Some((center, ccw)) = edge.arc else {
        let d = Vec2::new(b.x - a.x, b.y - a.y);
        return (Vec2::new(a.x + d.x * t, a.y + d.y * t), d);
    };
    let turn = arc_sweep(center, a, b, ccw);
    let dx = a.x - center.x;
    let dy = a.y - center.y;
    let (s, c) = libm::sincos(turn * t);
    let x = dx * c - dy * s;
    let y = dx * s + dy * c;
    (Vec2::new(center.x + x, center.y + y), Vec2::new(-turn * y, turn * x))
}

fn arc_sweep(center: Vec2, a: Vec2, b: Vec2, ccw: bool) -> f64 {
    let da = Vec2::new(a.x - center.x, a.y - center.y);
    let db = Vec2::new(b.x - center.x, b.y - center.y);
    let mut ang = libm::atan2(da.x * db.y - da.y * db.x, da.x * db.x + da.y * db.y);
    if ccw {
        if ang <= 0.0 {
            ang += TAU;
        }
    } else if ang >= 0.0 {
        ang -= TAU;
    }
    ang
}

fn carrier_of(edge: FlatCutEdge) -> Carrier {
    match edge.arc {
        Some((center, _)) => Carrier::Circle(center, libm::hypot(edge.ends[0].x - center.x, edge.ends[0].y - center.y)),
        None => Carrier::Line(edge.ends[0], edge.ends[1]),
    }
}

fn edge_param(edge: FlatCutEdge, p: Vec2) -> Option<f64> {
    let [a, b] = edge.ends;
    if let Some((center, ccw)) = edge.arc {
        let r = libm::hypot(a.x - center.x, a.y - center.y);
        if (libm::hypot(p.x - center.x, p.y - center.y) - r).abs() > 1e-6 * r.max(1.0) {
            return None;
        }
        let sweep = arc_sweep(center, a, b, ccw);
        let da = Vec2::new(a.x - center.x, a.y - center.y);
        let dp = Vec2::new(p.x - center.x, p.y - center.y);
        let mut ang = libm::atan2(da.x * dp.y - da.y * dp.x, da.x * dp.x + da.y * dp.y);
        if ccw {
            if ang < -1e-9 {
                ang += TAU;
            }
        } else if ang > 1e-9 {
            ang -= TAU;
        }
        let t = ang / sweep;
        (-1e-9..=1.0 + 1e-9).contains(&t).then_some(t.clamp(0.0, 1.0))
    } else {
        let d = Vec2::new(b.x - a.x, b.y - a.y);
        let len2 = d.x * d.x + d.y * d.y;
        if len2 == 0.0 {
            return None;
        }
        let t = ((p.x - a.x) * d.x + (p.y - a.y) * d.y) / len2;
        if !(-1e-9..=1.0 + 1e-9).contains(&t) {
            return None;
        }
        let proj = Vec2::new(a.x + d.x * t, a.y + d.y * t);
        let dist = libm::hypot(p.x - proj.x, p.y - proj.y);
        (dist <= 1e-6 * libm::sqrt(len2).max(1.0)).then_some(t.clamp(0.0, 1.0))
    }
}

fn loop_to_profile(edges: &[FlatCutEdge]) -> ProfileLoop {
    ProfileLoop {
        points: edges.iter().map(|e| e.ends[0]).collect(),
        arcs: edges.iter().map(|e| e.arc.map(|(center, ccw)| ProfileArc { center, ccw })).collect(),
        vertices: Vec::new(),
        sides: Vec::new(),
    }
}

fn reverse_edges(edges: &[FlatCutEdge]) -> Vec<FlatCutEdge> {
    edges.iter().rev().map(|e| FlatCutEdge { ends: [e.ends[1], e.ends[0]], arc: e.arc.map(|(c, ccw)| (c, !ccw)) }).collect()
}

fn split_edge_at(edge: FlatCutEdge, ts: &[f64]) -> Vec<FlatCutEdge> {
    let mut pts = Vec::with_capacity(ts.len() + 2);
    pts.push(edge.ends[0]);
    for &t in ts {
        pts.push(eval_edge(edge, t).0);
    }
    pts.push(edge.ends[1]);
    pts.windows(2).map(|w| FlatCutEdge { ends: [w[0], w[1]], arc: edge.arc }).collect()
}

pub(crate) fn cut_path_flange(flange: &PathFlange, feature: TopoId, sketch: &Placed) -> Result<PathFlange, BrepError> {
    let face = sketch.face.ok_or_else(|| BrepError::Sketch("a path flange cut needs a sketch on its planar panel".into()))?;
    if face != flange.face && flange.opposite != Some(face) {
        return Err(BrepError::Unsupported("a cut on a path flange needs a sketch on its planar panel or flat blank".into()));
    }
    let canon = canonical_frame(&flange.base, flange.face)?;
    let k = sketch.k_factor.unwrap_or(0.5);
    if !(0.0..=1.0).contains(&k) {
        return Err(BrepError::Degenerate(format!("a K-factor lies between 0 and 1, got {k}")));
    }
    let layout = StripLayout::new(flange, &canon, k)?;

    // Convert sketch profile loops into canonical 2D CCW loops.
    let found = profile_loops(feature, sketch)?;
    let flip_ccw = sketch.frame[3].dot(canon[3]) < 0.0;
    let to_canon = |p2: Vec2| {
        let p3 = sketch.frame[0] + sketch.frame[1] * p2.x + sketch.frame[2] * p2.y;
        to_2d(&canon, p3)
    };
    let mut raw_loops: Vec<Vec<FlatCutEdge>> = Vec::with_capacity(found.len());
    for f in &found {
        let n = f.ring.points.len();
        let mut edges = Vec::with_capacity(n);
        for i in 0..n {
            let a = to_canon(f.ring.points[i]);
            let b = to_canon(f.ring.points[(i + 1) % n]);
            let arc = f.ring.arcs[i].map(|arc| (to_canon(arc.center), if flip_ccw { !arc.ccw } else { arc.ccw }));
            edges.push(FlatCutEdge { ends: [a, b], arc });
        }
        let prof = loop_to_profile(&edges);
        if prof.area() < 0.0 {
            edges = reverse_edges(&edges);
        }
        raw_loops.push(edges);
    }

    // Build internal seams and outer blank boundary.
    let seams = build_seams(&layout);
    let (panel_edges, outer_blank_edges) = build_panel_and_outer(flange, &canon, &layout)?;

    // Check against outer boundary and existing cuts.
    for lp in &raw_loops {
        for &e in lp {
            for &outer in &outer_blank_edges {
                if edges_touch(e, outer) {
                    return Err(BrepError::Unsupported("a path flange cut cannot cross or touch the outer blank boundary".into()));
                }
            }
            for prev in &flange.cuts {
                for prev_lp in &prev.loops {
                    for &pe in &prev_lp.edges {
                        if edges_touch(e, pe) {
                            return Err(BrepError::Unsupported("a path flange cut cannot overlap an existing cut".into()));
                        }
                    }
                }
            }
        }
    }

    // Check if all loops lie strictly inside the panel (fast path).
    let mut touches_any_seam = false;
    let mut all_in_panel = true;
    for lp in &raw_loops {
        for &e in lp {
            for seam in &seams {
                if edges_touch(e, seam.1) {
                    touches_any_seam = true;
                    all_in_panel = false;
                }
            }
        }
        let mid = eval_edge(lp[0], 0.5).0;
        if layout.locate_in_strips(mid).is_some() {
            all_in_panel = false;
        }
    }

    if all_in_panel && !touches_any_seam {
        let panel_prof = loop_to_profile(&panel_edges);
        for lp in &raw_loops {
            let p = eval_edge(lp[0], 0.5).0;
            if panel_prof.winding(p) == 0 {
                return Err(BrepError::Degenerate("the cut lies outside the sheet".into()));
            }
        }
        let body = crate::cut::from_face(feature, &flange.body, sketch, crate::cut::Reach::Through)?;
        let mut out = flange.with_body(body, flange.straight.clone());
        out.cuts.push(PathCut {
            feature,
            k_factor: k,
            loops: raw_loops.into_iter().map(|edges| FlatCutLoop { edges, touches_bend_or_wall: false }).collect(),
        });
        return Ok(out);
    }

    // Validate that every loop lies inside the outer blank.
    let outer_prof = loop_to_profile(&outer_blank_edges);
    for lp in &raw_loops {
        let p = eval_edge(lp[0], 0.5).0;
        if outer_prof.winding(p) == 0 {
            return Err(BrepError::Degenerate("the cut lies outside the blank".into()));
        }
    }

    // Intersect cut loops with internal seams.
    let mut cut_sub_edges: Vec<(RegionId, FlatCutEdge)> = Vec::new();
    let mut seam_crossings: BTreeMap<SeamId, Vec<(f64, Vec2)>> = BTreeMap::new();
    let mut loop_records = Vec::with_capacity(raw_loops.len());

    for lp in raw_loops {
        let mut touches_bw = false;
        for &e in &lp {
            let mut ts = Vec::new();
            for &(seam_id, seam_edge) in &seams {
                for pt in crossings(carrier_of(e), carrier_of(seam_edge)) {
                    if let (Some(te), Some(ts_seam)) = (edge_param(e, pt), edge_param(seam_edge, pt)) {
                        if te <= 1e-7 || te >= 1.0 - 1e-7 || ts_seam <= 1e-7 || ts_seam >= 1.0 - 1e-7 {
                            return Err(BrepError::Unsupported("a path flange cut cannot pass through a seam corner".into()));
                        }
                        ts.push(te);
                        seam_crossings.entry(seam_id).or_default().push((ts_seam, pt));
                    }
                }
            }
            ts.sort_by(f64::total_cmp);
            ts.dedup_by(|a, b| (*a - *b).abs() < 1e-7);
            for sub in split_edge_at(e, &ts) {
                let mid = eval_edge(sub, 0.5).0;
                let reg = classify_point(&layout, mid);
                if reg != RegionId::Panel {
                    touches_bw = true;
                }
                cut_sub_edges.push((reg, sub));
            }
        }
        loop_records.push(FlatCutLoop { edges: lp, touches_bend_or_wall: touches_bw });
    }

    let body = build_cut_body(flange, feature, &canon, &layout, &seams, &seam_crossings, &cut_sub_edges, &loop_records)?;
    let mut out = flange.with_body(body, flange.straight.clone());
    out.cuts.push(PathCut { feature, k_factor: k, loops: loop_records });
    Ok(out)
}

fn edges_touch(a: FlatCutEdge, b: FlatCutEdge) -> bool {
    let ca = carrier_of(a);
    let cb = carrier_of(b);
    for p in crossings(ca, cb) {
        if edge_param(a, p).is_some() && edge_param(b, p).is_some() {
            return true;
        }
    }
    false
}

fn classify_point(layout: &StripLayout, q: Vec2) -> RegionId {
    layout.locate_in_strips(q).map_or(RegionId::Panel, |(r, _)| r)
}

fn build_seams(layout: &StripLayout) -> Vec<(SeamId, FlatCutEdge)> {
    let n = layout.strips.len();
    let mut seams = Vec::with_capacity(4 * n);
    let pt_at =
        |i: usize, d: f64| Vec2::new(layout.stations[i].0.x + layout.stations[i].1.x * d, layout.stations[i].0.y + layout.stations[i].1.y * d);
    for (i, &strip) in layout.strips.iter().enumerate() {
        let arc_of = match strip {
            StripGeom::Straight { .. } => None,
            StripGeom::Arc { center, ccw, .. } => Some((center, ccw)),
        };
        seams.push((SeamId::PanelBend(i), FlatCutEdge { ends: [pt_at(i, 0.0), pt_at(i + 1, 0.0)], arc: arc_of }));
        seams.push((SeamId::BendWall(i), FlatCutEdge { ends: [pt_at(i, layout.allowance), pt_at(i + 1, layout.allowance)], arc: arc_of }));
    }
    for i in 1..n {
        seams.push((SeamId::StationBend(i), FlatCutEdge { ends: [pt_at(i, 0.0), pt_at(i, layout.allowance)], arc: None }));
        seams.push((SeamId::StationWall(i), FlatCutEdge { ends: [pt_at(i, layout.allowance), pt_at(i, layout.width)], arc: None }));
    }
    seams
}

fn build_panel_and_outer(flange: &PathFlange, canon: &[Vec3; 4], layout: &StripLayout) -> Result<(Vec<FlatCutEdge>, Vec<FlatCutEdge>), BrepError> {
    let body = &*flange.base;
    let face_ix = body.faces().binary_search_by_key(&flange.face, |f| f.id).map_err(|_| BrepError::LostReference("path flange sheet face".into()))?;
    let half = |h: Ix| body.half_edges()[h as usize];
    let edge = |h: Ix| &body.edges()[half(h).edge as usize];
    let start = body
        .face_loops(face_ix as Ix)
        .flat_map(|l| body.loop_half_edges(l))
        .find(|&h| edge(h).id == flange.path[0])
        .ok_or_else(|| BrepError::LostReference("path flange's first edge".into()))?;
    let mut h = start;
    let mut panel_edges = Vec::new();
    let mut rest = Vec::new();
    let mut in_path = true;
    loop {
        let next = body.next(h);
        let a = to_2d(canon, body.point(half(h).origin));
        let b = to_2d(canon, body.point(half(next).origin));
        let e = edge(h);
        let arc = body.edge_arc(e).map(|arc| (to_2d(canon, arc.center), (arc.axis.dot(canon[3]) > 0.0) == (h == e.half)));
        let fe = FlatCutEdge { ends: [a, b], arc };
        panel_edges.push(fe);
        if in_path {
            if !flange.path.contains(&e.id) {
                in_path = false;
                rest.push(fe);
            }
        } else {
            rest.push(fe);
        }
        h = next;
        if h == start {
            break;
        }
    }
    let pt_at =
        |i: usize, d: f64| Vec2::new(layout.stations[i].0.x + layout.stations[i].1.x * d, layout.stations[i].0.y + layout.stations[i].1.y * d);
    let mut outer = Vec::new();
    outer.push(FlatCutEdge { ends: [pt_at(0, 0.0), pt_at(0, layout.width)], arc: None });
    for (i, &strip) in layout.strips.iter().enumerate() {
        let arc = match strip {
            StripGeom::Straight { .. } => None,
            StripGeom::Arc { center, ccw, .. } => Some((center, ccw)),
        };
        outer.push(FlatCutEdge { ends: [pt_at(i, layout.width), pt_at(i + 1, layout.width)], arc });
    }
    let n = layout.strips.len();
    outer.push(FlatCutEdge { ends: [pt_at(n, layout.width), pt_at(n, 0.0)], arc: None });
    outer.extend(rest);
    Ok((panel_edges, outer))
}

#[allow(clippy::too_many_arguments)]
fn build_cut_body(
    flange: &PathFlange,
    feature: TopoId,
    canon: &[Vec3; 4],
    layout: &StripLayout,
    seams: &[(SeamId, FlatCutEdge)],
    seam_crossings: &BTreeMap<SeamId, Vec<(f64, Vec2)>>,
    cut_sub_edges: &[(RegionId, FlatCutEdge)],
    loop_records: &[FlatCutLoop],
) -> Result<Body, BrepError> {
    let body = &flange.body;
    let role = |tag, a: TopoId, b: u64| TopoId::derive(tag).id(feature).id(a).index(b).finish();
    let r_in = flange.radius;
    let r_out = flange.radius + flange.thickness;

    let mut vertices: Vec<Vertex> = body.vertices().to_vec();
    let mut new_curves: Vec<CurveSpec> = Vec::new();
    let mut wall_faces: Vec<FaceSpec> = Vec::new();

    let opp = flange.opposite.ok_or_else(|| BrepError::Unsupported("path flange cut needs an opposite panel face".into()))?;
    // Map each RegionId to its inner/outer face IDs in `flange.base`.
    let base_face_ids = |reg: RegionId| -> (TopoId, TopoId) {
        match reg {
            RegionId::Panel => {
                if flange.inner_is_selected {
                    (flange.face, opp)
                } else {
                    (opp, flange.face)
                }
            }
            RegionId::Bend(i) => (
                TopoId::derive("path_flange.face").id(flange.feature).id(flange.path[i]).index(0).finish(),
                TopoId::derive("path_flange.face").id(flange.feature).id(flange.path[i]).index(4).finish(),
            ),
            RegionId::Wall(i) => (
                TopoId::derive("path_flange.face").id(flange.feature).id(flange.path[i]).index(1).finish(),
                TopoId::derive("path_flange.face").id(flange.feature).id(flange.path[i]).index(3).finish(),
            ),
        }
    };

    // Identify seam edges in `body` (from `flange.base` vertex IDs).
    let seam_edge_map = find_seam_edges(flange, body, seams)?;

    // Split crossed seams into kept sub-edges.
    // For each SeamId, map `(from_v_in, to_v_in)` -> list of `(v_in_start, v_in_end)` and `(v_out_start, v_out_end)`.
    let mut split_edge_replacements: BTreeMap<(TopoId, TopoId), Vec<[TopoId; 2]>> = BTreeMap::new();
    let loop_profs: Vec<ProfileLoop> = loop_records.iter().map(|l| loop_to_profile(&l.edges)).collect();
    let point_inside_any_cut = |p: Vec2| loop_profs.iter().any(|lp| lp.winding(p) != 0);

    // Map crossing 2D points to `(v_in, v_out)` IDs.
    let mut seam_crossing_verts: BTreeMap<SeamId, Vec<(f64, TopoId, TopoId)>> = BTreeMap::new();
    for (&seam_id, pts) in seam_crossings {
        let mut sorted = pts.clone();
        sorted.sort_by(|a, b| a.0.total_cmp(&b.0));
        sorted.dedup_by(|a, b| (a.0 - b.0).abs() < 1e-7);
        let region_for_eval = match seam_id {
            SeamId::PanelBend(_) => RegionId::Panel,
            SeamId::BendWall(i) => RegionId::Bend(i),
            SeamId::StationBend(i) => RegionId::Bend(i),
            SeamId::StationWall(i) => RegionId::Wall(i),
        };
        let mut v_list = Vec::with_capacity(sorted.len());
        for (idx, &(t, pt2)) in sorted.iter().enumerate() {
            let p_in = layout.map_point_3d(flange, canon, region_for_eval, pt2, r_in);
            let p_out = layout.map_point_3d(flange, canon, region_for_eval, pt2, r_out);
            let id_in = role("path_flange.cut_seam_v", feature, ((seam_tag(seam_id) as u64) << 20) | ((idx as u64) << 1));
            let id_out = role("path_flange.cut_seam_v", feature, ((seam_tag(seam_id) as u64) << 20) | ((idx as u64) << 1) | 1);
            vertices.push(Vertex { id: id_in, point: p_in });
            vertices.push(Vertex { id: id_out, point: p_out });
            v_list.push((t, id_in, id_out));
        }
        seam_crossing_verts.insert(seam_id, v_list.clone());

        let seam_edge = seams.iter().find(|(id, _)| *id == seam_id).ok_or_else(|| BrepError::LostReference("seam edge".into()))?.1;
        let Some(&(in_a, in_b, out_a, out_b, curve_in, curve_out)) = seam_edge_map.get(&seam_id) else {
            return Err(BrepError::Unsupported("seam edge was already split by a previous cut".into()));
        };
        let mut chain_in = vec![in_a];
        let mut chain_out = vec![out_a];
        let mut ts = vec![0.0];
        for &(t, vi, vo) in &v_list {
            chain_in.push(vi);
            chain_out.push(vo);
            ts.push(t);
        }
        chain_in.push(in_b);
        chain_out.push(out_b);
        ts.push(1.0);

        let mut kept_in = Vec::new();
        let mut kept_out = Vec::new();
        for w in 0..ts.len() - 1 {
            let mid_t = 0.5 * (ts[w] + ts[w + 1]);
            let mid_pt = eval_edge(seam_edge, mid_t).0;
            if !point_inside_any_cut(mid_pt) {
                kept_in.push([chain_in[w], chain_in[w + 1]]);
                kept_out.push([chain_out[w], chain_out[w + 1]]);
                if let Some(c) = curve_in {
                    new_curves.push(CurveSpec { from: chain_in[w], to: chain_in[w + 1], curve: c });
                }
                if let Some(c) = curve_out {
                    new_curves.push(CurveSpec { from: chain_out[w], to: chain_out[w + 1], curve: c });
                }
            }
        }
        split_edge_replacements.insert((in_a, in_b), kept_in.clone());
        split_edge_replacements.insert((in_b, in_a), kept_in.iter().rev().map(|&[a, b]| [b, a]).collect());
        split_edge_replacements.insert((out_a, out_b), kept_out.clone());
        split_edge_replacements.insert((out_b, out_a), kept_out.iter().rev().map(|&[a, b]| [b, a]).collect());
    }

    // Create cut vertices and cut edges/walls for each sub-edge in `cut_sub_edges`.
    // Helper to look up or create vertex pair `(v_in, v_out)` for a 2D point `pt`.
    let mut pt_verts: Vec<(Vec2, TopoId, TopoId)> = Vec::new();
    for (&seam_id, v_list) in &seam_crossing_verts {
        let seam_edge = seams.iter().find(|(id, _)| *id == seam_id).ok_or_else(|| BrepError::LostReference("seam edge".into()))?.1;
        for &(t, vi, vo) in v_list {
            pt_verts.push((eval_edge(seam_edge, t).0, vi, vo));
        }
    }
    let mut next_v_ix = 0u64;
    let mut get_or_make_vert = |pt: Vec2, region: RegionId, vertices: &mut Vec<Vertex>| -> (TopoId, TopoId) {
        if let Some(&(_, vi, vo)) = pt_verts.iter().find(|(p, _, _)| libm::hypot(p.x - pt.x, p.y - pt.y) < 1e-6) {
            return (vi, vo);
        }
        let idx = next_v_ix;
        next_v_ix += 1;
        let vi = role("path_flange.cut_v", feature, idx << 1);
        let vo = role("path_flange.cut_v", feature, (idx << 1) | 1);
        vertices.push(Vertex { id: vi, point: layout.map_point_3d(flange, canon, region, pt, r_in) });
        vertices.push(Vertex { id: vo, point: layout.map_point_3d(flange, canon, region, pt, r_out) });
        pt_verts.push((pt, vi, vo));
        (vi, vo)
    };

    // Directed edges for each `(RegionId, is_inner)` face: `(from_id, to_id)`.
    let mut region_cut_edges: BTreeMap<(RegionId, bool), Vec<[TopoId; 2]>> = BTreeMap::new();
    let mut wall_ix = 0u64;

    for &(region, edge) in cut_sub_edges {
        // Determine number of subdivisions so curvature/angle stays <= pi/6.
        let m = match region {
            RegionId::Panel => {
                edge.arc.map_or(1, |(c, ccw)| (arc_sweep(c, edge.ends[0], edge.ends[1], ccw).abs() / FRAC_PI_6).ceil().max(2.0) as usize)
            }
            _ => {
                let arc_steps =
                    edge.arc.map_or(1, |(c, ccw)| (arc_sweep(c, edge.ends[0], edge.ends[1], ccw).abs() / FRAC_PI_6).ceil().max(1.0) as usize);
                let bend_steps = match region {
                    RegionId::Bend(_) => 4,
                    _ => 2,
                };
                arc_steps.max(bend_steps)
            }
        };

        for seg_k in 0..m {
            let t0 = seg_k as f64 / m as f64;
            let t1 = (seg_k + 1) as f64 / m as f64;
            let dt = t1 - t0;
            let (q_a, dq_a_raw) = eval_edge(edge, t0);
            let (q_b, dq_b_raw) = eval_edge(edge, t1);
            // Remember: `raw_loops` is CCW in canonical 2D.
            // On `self.face`, a hole loop must run CW in canonical 2D (`b -> a`).
            // If `inner_is_selected`, `self.face` is `inner` (`b -> a` on inner, `a -> b` on outer).
            // If `!inner_is_selected`, `self.face` is `outer` (`b -> a` on outer, `a -> b` on inner).
            let (va_in, va_out) = get_or_make_vert(q_a, region, &mut vertices);
            let (vb_in, vb_out) = get_or_make_vert(q_b, region, &mut vertices);
            let (in_from, in_to, out_from, out_to) =
                if flange.inner_is_selected { (vb_in, va_in, va_out, vb_out) } else { (va_in, vb_in, vb_out, va_out) };
            region_cut_edges.entry((region, true)).or_default().push([in_from, in_to]);
            region_cut_edges.entry((region, false)).or_default().push([out_from, out_to]);

            let find_pt = |id: TopoId| -> Result<Vec3, BrepError> {
                vertices.iter().find(|v| v.id == id).map(|v| v.point).ok_or_else(|| BrepError::LostReference("cut vertex".into()))
            };
            let p_in_a = find_pt(va_in)?;
            let p_in_b = find_pt(vb_in)?;
            let p_out_a = find_pt(va_out)?;
            let p_out_b = find_pt(vb_out)?;

            let idx = wall_ix;
            wall_ix += 1;
            let wall_id = role("path_flange.cut_wall", feature, idx);

            if region == RegionId::Panel || matches!(region, RegionId::Wall(i) if matches!(layout.strips[i], StripGeom::Straight { .. })) {
                // Exact Plane or Cylinder wall!
                if let Some((center2, _)) = edge.arc {
                    let axis = match region {
                        RegionId::Panel => canon[3],
                        RegionId::Wall(i) => match layout.strips[i] {
                            StripGeom::Straight { outward, .. } => canon[1] * outward.x + canon[2] * outward.y,
                            StripGeom::Arc { .. } => unreachable!(),
                        },
                        RegionId::Bend(_) => unreachable!(),
                    };
                    let c_in = layout.map_point_3d(flange, canon, region, center2, r_in);
                    let c_out = layout.map_point_3d(flange, canon, region, center2, r_out);
                    let rad = libm::hypot(q_a.x - center2.x, q_a.y - center2.y);
                    let same_sense = (p_in_a - c_in).cross(p_in_b - c_in).dot(axis) > 0.0;
                    let arc_axis = if same_sense { axis } else { -axis };
                    new_curves.push(CurveSpec { from: va_in, to: vb_in, curve: Curve::Arc(Arc { center: c_in, axis: arc_axis, radius: rad }) });
                    new_curves.push(CurveSpec { from: va_out, to: vb_out, curve: Curve::Arc(Arc { center: c_out, axis: arc_axis, radius: rad }) });
                    wall_faces.push(FaceSpec {
                        id: wall_id,
                        surface: Surface::Cylinder(Cylinder { origin: c_in, axis, radius: rad, convex: false }),
                        loops: vec![if flange.inner_is_selected { vec![va_in, vb_in, vb_out, va_out] } else { vec![vb_in, va_in, va_out, vb_out] }],
                    });
                } else {
                    let normal = unit((p_in_a - p_in_b).cross(p_out_b - p_in_b));
                    // Orient normal into the hole (same direction as loop normal).
                    let wall_loop = if flange.inner_is_selected { vec![va_in, vb_in, vb_out, va_out] } else { vec![vb_in, va_in, va_out, vb_out] };
                    let w_n = unit((p_in_b - p_in_a).cross(p_out_b - p_in_b));
                    let wall_normal = if flange.inner_is_selected { w_n } else { -w_n };
                    let _ = normal;
                    wall_faces.push(FaceSpec {
                        id: wall_id,
                        surface: Surface::Plane(Plane { origin: p_in_a, normal: wall_normal }),
                        loops: vec![wall_loop],
                    });
                }
            } else {
                // Curved Bend or Cylindrical Wall: Hermite Cubic + Bicubic wall.
                let dq_a = Vec2::new(dq_a_raw.x * dt, dq_a_raw.y * dt);
                let dq_b = Vec2::new(dq_b_raw.x * dt, dq_b_raw.y * dt);
                let d_in_a = layout.map_deriv_3d(flange, canon, region, q_a, dq_a, r_in);
                let d_in_b = layout.map_deriv_3d(flange, canon, region, q_b, dq_b, r_in);
                let d_out_a = layout.map_deriv_3d(flange, canon, region, q_a, dq_a, r_out);
                let d_out_b = layout.map_deriv_3d(flange, canon, region, q_b, dq_b, r_out);

                let c_in = Cubic::hermite([p_in_a, p_in_b], [d_in_a, d_in_b]);
                let c_out = Cubic::hermite([p_out_a, p_out_b], [d_out_a, d_out_b]);
                new_curves.push(CurveSpec { from: va_in, to: vb_in, curve: Curve::Cubic(c_in) });
                new_curves.push(CurveSpec { from: va_out, to: vb_out, curve: Curve::Cubic(c_out) });

                let (wall, wall_loop) = if flange.inner_is_selected {
                    let patch = Bicubic::hermite([
                        [p_in_a, d_in_a, p_out_a - p_in_a, d_out_a - d_in_a],
                        [p_out_a, d_out_a, p_out_a - p_in_a, d_out_a - d_in_a],
                        [p_in_b, d_in_b, p_out_b - p_in_b, d_out_b - d_in_b],
                        [p_out_b, d_out_b, p_out_b - p_in_b, d_out_b - d_in_b],
                    ]);
                    (patch, vec![va_in, vb_in, vb_out, va_out])
                } else {
                    let patch = Bicubic::hermite([
                        [p_in_b, -d_in_b, p_out_b - p_in_b, -(d_out_b - d_in_b)],
                        [p_out_b, -d_out_b, p_out_b - p_in_b, -(d_out_b - d_in_b)],
                        [p_in_a, -d_in_a, p_out_a - p_in_a, -(d_out_a - d_in_a)],
                        [p_out_a, -d_out_a, p_out_a - p_in_a, -(d_out_a - d_in_a)],
                    ]);
                    (patch, vec![vb_in, va_in, va_out, vb_out])
                };
                wall_faces.push(FaceSpec { id: wall_id, surface: Surface::Bicubic(wall), loops: vec![wall_loop] });
            }
        }
    }

    // Collect affected `(RegionId, is_inner)` faces.
    let mut affected_faces: BTreeSet<TopoId> = BTreeSet::new();
    let mut face_to_region: BTreeMap<TopoId, (RegionId, bool)> = BTreeMap::new();
    for reg in
        std::iter::once(RegionId::Panel).chain((0..layout.strips.len()).map(RegionId::Bend)).chain((0..layout.strips.len()).map(RegionId::Wall))
    {
        let (f_in, f_out) = base_face_ids(reg);
        face_to_region.insert(f_in, (reg, true));
        face_to_region.insert(f_out, (reg, false));
        if region_cut_edges.contains_key(&(reg, true)) || region_cut_edges.contains_key(&(reg, false)) {
            affected_faces.insert(f_in);
            affected_faces.insert(f_out);
        }
    }
    for &seam_id in seam_crossings.keys() {
        let regs = match seam_id {
            SeamId::PanelBend(i) => [RegionId::Panel, RegionId::Bend(i)],
            SeamId::BendWall(i) => [RegionId::Bend(i), RegionId::Wall(i)],
            SeamId::StationBend(i) => [RegionId::Bend(i - 1), RegionId::Bend(i)],
            SeamId::StationWall(i) => [RegionId::Wall(i - 1), RegionId::Wall(i)],
        };
        for reg in regs {
            let (f_in, f_out) = base_face_ids(reg);
            affected_faces.insert(f_in);
            affected_faces.insert(f_out);
        }
    }

    // Build final faces.
    let mut faces: Vec<FaceSpec> = Vec::new();
    for f_ix in 0..body.faces().len() as Ix {
        let spec = body.face_spec(f_ix);
        if !affected_faces.contains(&spec.id) {
            faces.push(spec);
            continue;
        }
        let (region, is_inner) = face_to_region[&spec.id];
        let mut directed: Vec<[TopoId; 2]> = Vec::new();
        for lp in &spec.loops {
            for k in 0..lp.len() {
                let a = lp[k];
                let b = lp[(k + 1) % lp.len()];
                if let Some(repl) = split_edge_replacements.get(&(a, b)) {
                    directed.extend(repl.iter().copied());
                } else {
                    directed.push([a, b]);
                }
            }
        }
        if let Some(cuts) = region_cut_edges.get(&(region, is_inner)) {
            directed.extend(cuts.iter().copied());
        }
        let cycles = trace_cycles(&directed)?;
        let rebuilt = group_cycles_into_faces(spec.id, spec.surface, &cycles, &vertices, region, is_inner, flange, canon, layout)?;
        faces.extend(rebuilt);
    }
    faces.extend(wall_faces);

    // Keep existing curves whose edge endpoints still exist in the rebuilt faces.
    let mut active_edges: BTreeSet<(TopoId, TopoId)> = BTreeSet::new();
    for f in &faces {
        for lp in &f.loops {
            for k in 0..lp.len() {
                let a = lp[k];
                let b = lp[(k + 1) % lp.len()];
                active_edges.insert((a.min(b), a.max(b)));
            }
        }
    }
    let mut curves: Vec<CurveSpec> =
        body.curve_specs().into_iter().filter(|c| active_edges.contains(&(c.from.min(c.to), c.from.max(c.to)))).collect();
    curves.extend(new_curves);

    // Retain only vertices referenced by at least one face.
    let used_verts: BTreeSet<TopoId> = faces.iter().flat_map(|f| f.loops.iter().flatten().copied()).collect();
    vertices.retain(|v| used_verts.contains(&v.id));

    build_with_curves(vertices, faces, curves)
}

fn seam_tag(seam: SeamId) -> u32 {
    match seam {
        SeamId::PanelBend(i) => (i as u32) << 2,
        SeamId::BendWall(i) => ((i as u32) << 2) | 1,
        SeamId::StationBend(i) => ((i as u32) << 2) | 2,
        SeamId::StationWall(i) => ((i as u32) << 2) | 3,
    }
}

fn quad_opposite(base: &Body, face_id: TopoId, u: TopoId, v: TopoId) -> Result<(TopoId, TopoId), BrepError> {
    let f_ix = base.faces().binary_search_by_key(&face_id, |f| f.id).map_err(|_| BrepError::LostReference("path flange quad face".into()))?;
    let spec = base.face_spec(f_ix as Ix);
    let lp = spec.loops.first().filter(|lp| lp.len() == 4).ok_or_else(|| BrepError::LostReference("path flange quad loop".into()))?;
    for j in 0..4 {
        let a = lp[j];
        let b = lp[(j + 1) % 4];
        if a == u && b == v {
            return Ok((lp[(j + 3) % 4], lp[(j + 2) % 4]));
        }
        if a == v && b == u {
            return Ok((lp[(j + 2) % 4], lp[(j + 3) % 4]));
        }
    }
    Err(BrepError::LostReference("path flange quad edge".into()))
}

#[allow(clippy::type_complexity)]
fn find_seam_edges(
    flange: &PathFlange,
    body: &Body,
    seams: &[(SeamId, FlatCutEdge)],
) -> Result<BTreeMap<SeamId, (TopoId, TopoId, TopoId, TopoId, Option<Curve>, Option<Curve>)>, BrepError> {
    let mut map = BTreeMap::new();
    let mut edge_lookup: BTreeMap<(TopoId, TopoId), Option<Curve>> = BTreeMap::new();
    for e in body.edges() {
        let h = e.half;
        let a = body.vertices()[body.half_edges()[h as usize].origin as usize].id;
        let b = body.vertices()[body.half_edges()[body.half_edges()[h as usize].twin as usize].origin as usize].id;
        let c = body.edge_curve(e);
        edge_lookup.insert((a, b), c);
        edge_lookup.insert((b, a), c.map(|cv| cv.reversed()));
    }

    let base = &*flange.base;
    let face_ix = base.faces().binary_search_by_key(&flange.face, |f| f.id).map_err(|_| BrepError::LostReference("path flange face".into()))?;
    let half = |h: Ix| base.half_edges()[h as usize];
    let edge = |h: Ix| &base.edges()[half(h).edge as usize];
    let start = base
        .face_loops(face_ix as Ix)
        .flat_map(|l| base.loop_half_edges(l))
        .find(|&h| edge(h).id == flange.path[0])
        .ok_or_else(|| BrepError::LostReference("path flange first edge".into()))?;

    let n = flange.path.len();
    let mut station_ids = vec![[TopoId(0); 6]; n + 1];
    let mut h = start;
    for i in 0..n {
        let chosen_a = base.vertices()[half(h).origin as usize].id;
        let chosen_b = base.vertices()[half(base.next(h)).origin as usize].id;
        let face_id = |k: u64| TopoId::derive("path_flange.face").id(flange.feature).id(flange.path[i]).index(k).finish();
        let (mut a, mut b) = ([TopoId(0); 6], [TopoId(0); 6]);
        if flange.inner_is_selected {
            (a[0], b[0]) = (chosen_a, chosen_b);
            for k in 0..5 {
                (a[k + 1], b[k + 1]) = quad_opposite(base, face_id(k as u64), a[k], b[k])?;
            }
        } else {
            (a[5], b[5]) = (chosen_a, chosen_b);
            for k in (0..5).rev() {
                (a[k], b[k]) = quad_opposite(base, face_id(k as u64), a[k + 1], b[k + 1])?;
            }
        }
        station_ids[i] = a;
        if i == n - 1 {
            station_ids[n] = b;
        }
        h = base.next(h);
    }

    for &(seam_id, _) in seams {
        let (in_a, in_b, out_a, out_b) = match seam_id {
            SeamId::PanelBend(i) => (station_ids[i][0], station_ids[i + 1][0], station_ids[i][5], station_ids[i + 1][5]),
            SeamId::BendWall(i) => (station_ids[i][1], station_ids[i + 1][1], station_ids[i][4], station_ids[i + 1][4]),
            SeamId::StationBend(i) => (station_ids[i][0], station_ids[i][1], station_ids[i][5], station_ids[i][4]),
            SeamId::StationWall(i) => (station_ids[i][1], station_ids[i][2], station_ids[i][4], station_ids[i][3]),
        };
        if let (Some(&c_in), Some(&c_out)) = (edge_lookup.get(&(in_a, in_b)), edge_lookup.get(&(out_a, out_b))) {
            map.insert(seam_id, (in_a, in_b, out_a, out_b, c_in, c_out));
        }
    }
    Ok(map)
}

fn trace_cycles(directed: &[[TopoId; 2]]) -> Result<Vec<Vec<TopoId>>, BrepError> {
    let mut adj: BTreeMap<TopoId, Vec<TopoId>> = BTreeMap::new();
    for &[a, b] in directed {
        adj.entry(a).or_default().push(b);
    }
    let mut cycles = Vec::new();
    while let Some(start) = adj.iter().find_map(|(&k, nexts)| (!nexts.is_empty()).then_some(k)) {
        let mut ring = vec![start];
        let mut cur = adj.get_mut(&start).and_then(Vec::pop).ok_or_else(|| BrepError::Degenerate("open cycle in cut face".into()))?;
        while cur != start {
            ring.push(cur);
            cur = adj.get_mut(&cur).and_then(Vec::pop).ok_or_else(|| BrepError::Degenerate("open cycle in cut face".into()))?;
        }
        cycles.push(ring);
    }
    Ok(cycles)
}

#[allow(clippy::too_many_arguments)]
fn group_cycles_into_faces(
    base_id: TopoId,
    surface: Surface,
    cycles: &[Vec<TopoId>],
    vertices: &[Vertex],
    region: RegionId,
    is_inner: bool,
    flange: &PathFlange,
    canon: &[Vec3; 4],
    layout: &StripLayout,
) -> Result<Vec<FaceSpec>, BrepError> {
    if cycles.len() == 1 {
        return Ok(vec![FaceSpec { id: base_id, surface, loops: cycles.to_vec() }]);
    }
    let vpos = |id: TopoId| vertices.iter().find(|v| v.id == id).map(|v| v.point).unwrap_or(Vec3::ZERO);
    let project_local = |p: Vec3| -> Vec2 {
        match region {
            RegionId::Panel => to_2d(canon, p),
            RegionId::Bend(_) | RegionId::Wall(_) => {
                let idx = match region {
                    RegionId::Bend(i) | RegionId::Wall(i) => i,
                    RegionId::Panel => unreachable!(),
                };
                match layout.strips[idx] {
                    StripGeom::Straight { p0, tangent, .. } => {
                        let q = to_2d(canon, p);
                        let rel = Vec2::new(q.x - p0.x, q.y - p0.y);
                        let s = rel.x * tangent.x + rel.y * tangent.y;
                        let up = if flange.inner_is_selected { canon[3] } else { -canon[3] };
                        let z = (p - canon[0]).dot(up);
                        if matches!(region, RegionId::Bend(_)) {
                            let d_out = rel.x * layout.stations[idx].1.x + rel.y * layout.stations[idx].1.y;
                            let phi = libm::atan2(z - flange.radius, d_out);
                            Vec2::new(s, phi)
                        } else {
                            Vec2::new(s, z)
                        }
                    }
                    StripGeom::Arc { center, r_base, sense, .. } => {
                        let q = to_2d(canon, p);
                        let rel = Vec2::new(q.x - center.x, q.y - center.y);
                        let th = libm::atan2(rel.y, rel.x);
                        let dist = libm::hypot(rel.x, rel.y);
                        let up = if flange.inner_is_selected { canon[3] } else { -canon[3] };
                        let z = (p - canon[0]).dot(up);
                        if matches!(region, RegionId::Bend(_)) {
                            let phi = libm::atan2(z - flange.radius, sense * (dist - r_base));
                            Vec2::new(th, phi)
                        } else {
                            Vec2::new(th, z)
                        }
                    }
                }
            }
        }
    };

    let signed_area = |ring: &[Vec2]| -> f64 {
        let mut s = 0.0;
        for i in 0..ring.len() {
            let a = ring[i];
            let b = ring[(i + 1) % ring.len()];
            s += a.x * b.y - b.x * a.y;
        }
        0.5 * s
    };

    let rings_2d: Vec<Vec<Vec2>> = cycles.iter().map(|c| c.iter().map(|&id| project_local(vpos(id))).collect()).collect();
    let areas: Vec<f64> = rings_2d.iter().map(|r| signed_area(r)).collect();

    // Outer loops have the dominant area sign (the largest absolute area cycle).
    let max_ix = areas.iter().enumerate().max_by(|a, b| a.1.abs().total_cmp(&b.1.abs())).map_or(0, |(i, _)| i);
    let outer_sign = areas[max_ix] >= 0.0;
    let outers: Vec<usize> = (0..cycles.len()).filter(|&i| (areas[i] >= 0.0) == outer_sign).collect();
    let holes: Vec<usize> = (0..cycles.len()).filter(|&i| (areas[i] >= 0.0) != outer_sign).collect();

    let mut groups: Vec<Vec<Vec<TopoId>>> = outers.iter().map(|&i| vec![cycles[i].clone()]).collect();
    let point_in_ring = |p: Vec2, ring: &[Vec2]| -> bool {
        let mut inside = false;
        for i in 0..ring.len() {
            let a = ring[i];
            let b = ring[(i + 1) % ring.len()];
            if ((a.y > p.y) != (b.y > p.y)) && (p.x < (b.x - a.x) * (p.y - a.y) / (b.y - a.y) + a.x) {
                inside = !inside;
            }
        }
        inside
    };
    for h_ix in holes {
        let pt = rings_2d[h_ix][0];
        let host = outers
            .iter()
            .enumerate()
            .filter(|&(_, &o_ix)| point_in_ring(pt, &rings_2d[o_ix]))
            .min_by(|&(_, &a), &(_, &b)| areas[a].abs().total_cmp(&areas[b].abs()))
            .map_or(0, |(k, _)| k);
        groups[host].push(cycles[h_ix].clone());
    }

    let _ = is_inner;
    Ok(groups
        .into_iter()
        .enumerate()
        .map(|(k, loops)| FaceSpec {
            id: if k == 0 { base_id } else { TopoId::derive("path_flange.split_face").id(base_id).index(k as u64).finish() },
            surface,
            loops,
        })
        .collect())
}
