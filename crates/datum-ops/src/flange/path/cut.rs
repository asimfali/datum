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
use crate::sketch::{ChainPiece, face_plane, profile_loops};
use crate::unfold::neutral;

const EPS: f64 = 1e-9;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum RegionId {
    Panel,
    Bend(usize),
    Wall(usize),
    Span(usize, usize),
    Thickness(TopoId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum SeamId {
    PanelBend(usize),
    BendWall(usize),
    StationBend(usize),
    StationWall(usize),
    SpanBoundary(usize, usize),
    StationSpan(usize, usize),
    Rim(usize, TopoId),
    PanelEdge(TopoId, TopoId),
    EndCap(usize, TopoId),
}

#[derive(Clone, Copy, Debug)]
struct SpanSlice {
    span: super::profile::ProfileSpan,
    d0: f64,
    d1: f64,
    faces: [TopoId; 2], // [top (is_face_side=true), bot (is_face_side=false)]
}

#[derive(Clone, Copy, Debug)]
enum StripGeom {
    Straight { p0: Vec2, tangent: Vec2, outward: Vec2, len: f64 },
    Arc { center: Vec2, r_base: f64, angle0: f64, sweep: f64, ccw: bool, sense: f64 },
}

#[derive(Clone, Debug)]
struct StripInfo {
    geom: StripGeom,
    p0: Vec2,
    p1: Vec2,
    out0: Vec2,
    out1: Vec2,
    edge_id: TopoId,
    radius: f64,
    angle: f64,
    r_n: f64,
    allowance: f64,
    d_start: f64,
    width: f64,
    inner_is_selected: bool,
    bend_faces: [TopoId; 2], // [inner, outer]
    wall_faces: [TopoId; 2], // [inner, outer]
    spans: Vec<SpanSlice>,
}

pub(crate) struct StripLayout {
    path_count: usize,
    closed: bool,
    strips: Vec<StripInfo>,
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

pub(super) fn unit2(v: Vec2) -> Vec2 {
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
                let prev = if flange.closed && i == 0 { Some(path_hes[path_hes.len() - 1]) } else { i.checked_sub(1).map(|j| path_hes[j]) };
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

        let path_rn = neutral(flange.radius, flange.radius + flange.thickness, k);
        let right_angle = crate::sketch::within_rounding((flange.angle - FRAC_PI_2).abs(), 1.0);
        let path_angle = if right_angle { FRAC_PI_2 } else { flange.angle };
        let path_allowance = path_angle * path_rn;
        let path_width = path_allowance + flange.height;

        let mut strips = Vec::with_capacity(path_hes.len() + flange.straight.len());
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
            let face_id = |idx: u64| TopoId::derive("path_flange.face").id(flange.feature).id(e.id).index(idx).finish();
            let (d_start, width, spans) = if flange.profile_spans.is_empty() {
                (0.0, path_width, Vec::new())
            } else {
                let mut acc = flange.u_start;
                let mut slices = Vec::with_capacity(flange.profile_spans.len());
                for (span_ix, &span) in flange.profile_spans.iter().enumerate() {
                    let len = match span {
                        super::profile::ProfileSpan::Bend { r_top, r_bot, angle0, angle1, .. } => {
                            (angle1 - angle0).abs() * neutral(r_top.min(r_bot), r_top.max(r_bot), k)
                        }
                        super::profile::ProfileSpan::Flat { len, .. } => len,
                    };
                    let d0 = acc;
                    let d1 = acc + len;
                    acc = d1;
                    slices.push(SpanSlice { span, d0, d1, faces: [face_id((span_ix as u64) * 2), face_id((span_ix as u64) * 2 + 1)] });
                }
                (flange.u_start, acc, slices)
            };
            strips.push(StripInfo {
                geom,
                p0,
                p1,
                out0: stations[i].1,
                out1: stations[i + 1].1,
                edge_id: e.id,
                radius: flange.radius,
                angle: path_angle,
                r_n: path_rn,
                allowance: path_allowance,
                d_start,
                width,
                inner_is_selected: flange.inner_is_selected,
                bend_faces: [face_id(0), face_id(4)],
                wall_faces: [face_id(1), face_id(3)],
                spans,
            });
        }

        for f in &flange.straight {
            let hx = body
                .face_loops(face_index as Ix)
                .flat_map(|l| body.loop_half_edges(l))
                .find(|&hx| edge(hx).id == f.edge)
                .ok_or_else(|| BrepError::LostReference("panel flange edge on sheet face".into()))?;
            let p0 = to_2d(canon, point(hx));
            let p1 = to_2d(canon, point(body.next(hx)));
            let tangent = unit2(Vec2::new(p1.x - p0.x, p1.y - p0.y));
            let len = libm::hypot(p1.x - p0.x, p1.y - p0.y);
            let out3 = end_normal(hx, false);
            let outward = Vec2::new(out3.dot(canon[1]), out3.dot(canon[2]));
            let r_n = neutral(f.radius, f.radius + flange.thickness, k);
            let allowance = f.angle * r_n;
            let width = allowance + f.wall;
            let fid = |tag: &str| TopoId::derive(tag).id(f.feature).id(f.key).index(0).finish();
            strips.push(StripInfo {
                geom: StripGeom::Straight { p0, tangent, outward, len },
                p0,
                p1,
                out0: outward,
                out1: outward,
                edge_id: f.edge,
                radius: f.radius,
                angle: f.angle,
                r_n,
                allowance,
                d_start: 0.0,
                width,
                inner_is_selected: f.inner_is_selected,
                bend_faces: [fid("flange.bend_in"), fid("flange.bend_out")],
                wall_faces: [fid("flange.wall_in"), fid("flange.wall_out")],
                spans: Vec::new(),
            });
        }

        Ok(Self { path_count: path_hes.len(), closed: flange.closed, strips })
    }

    /// Classify a canonical 2D point into `(RegionId, (u, d))` if it lies in a bend or wall strip,
    /// or `None` if it lies outside all strips (e.g. in `Panel`).
    fn locate_in_strips(&self, q: Vec2) -> Option<(RegionId, Vec2)> {
        let classify_d = |i: usize, strip: &StripInfo, d: f64| {
            if !strip.spans.is_empty() {
                let span_ix = strip.spans.iter().position(|s| d <= s.d1 + EPS).unwrap_or(strip.spans.len() - 1);
                RegionId::Span(i, span_ix)
            } else if d <= strip.allowance + EPS {
                RegionId::Bend(i)
            } else {
                RegionId::Wall(i)
            }
        };
        for (i, strip) in self.strips.iter().enumerate() {
            match strip.geom {
                StripGeom::Straight { p0, tangent, outward, len } => {
                    let rel = Vec2::new(q.x - p0.x, q.y - p0.y);
                    let s = rel.x * tangent.x + rel.y * tangent.y;
                    let d = rel.x * outward.x + rel.y * outward.y;
                    if s >= -EPS && s <= len + EPS && d >= strip.d_start - EPS && d <= strip.width + EPS {
                        return Some((classify_d(i, strip, d), Vec2::new(s, d)));
                    }
                }
                StripGeom::Arc { center, r_base, angle0, sweep, ccw, sense } => {
                    let rel = Vec2::new(q.x - center.x, q.y - center.y);
                    let dist = libm::hypot(rel.x, rel.y);
                    let d = sense * (dist - r_base);
                    if d < strip.d_start - EPS || d > strip.width + EPS {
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
                    return Some((classify_d(i, strip, d), Vec2::new(da, d)));
                }
            }
        }
        None
    }

    pub(crate) fn remap_point(&self, q: Vec2, target: &Self) -> Vec2 {
        let Some((reg, sd)) = self.locate_in_strips(q) else {
            return q;
        };
        let (strip_ix, d, span_ix) = match reg {
            RegionId::Bend(i) | RegionId::Wall(i) => (i, sd.y, None),
            RegionId::Span(i, k) => (i, sd.y, Some(k)),
            RegionId::Panel | RegionId::Thickness(_) => return q,
        };
        let s_from = &self.strips[strip_ix];
        let s_to = &target.strips[strip_ix];
        let new_d = if let Some(k) = span_ix {
            let sf = &s_from.spans[k];
            let st = &s_to.spans[k];
            let t = ((d - sf.d0) / (sf.d1 - sf.d0).max(1e-12)).clamp(0.0, 1.0);
            st.d0 + t * (st.d1 - st.d0)
        } else {
            if d <= 0.0 {
                return q;
            }
            if d <= s_from.allowance { d * (s_to.r_n / s_from.r_n) } else { d - s_from.allowance + s_to.allowance }
        };
        match s_from.geom {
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

    fn map_point_3d(&self, flange: &PathFlange, canon: &[Vec3; 4], region: RegionId, q: Vec2, is_face_side: bool) -> Vec3 {
        match region {
            RegionId::Panel | RegionId::Thickness(_) => {
                let p = from_2d(canon, q);
                if is_face_side { p } else { p - canon[3] * flange.thickness }
            }
            RegionId::Bend(i) => {
                let s_info = &self.strips[i];
                let is_inner = is_face_side == s_info.inner_is_selected;
                let r = if is_inner { s_info.radius } else { s_info.radius + flange.thickness };
                let up = if s_info.inner_is_selected { canon[3] } else { -canon[3] };
                let base_pt = |q2: Vec2| {
                    let p = from_2d(canon, q2);
                    if s_info.inner_is_selected { p } else { p - canon[3] * flange.thickness }
                };
                match s_info.geom {
                    StripGeom::Straight { p0, tangent, outward, .. } => {
                        let rel = Vec2::new(q.x - p0.x, q.y - p0.y);
                        let s = rel.x * tangent.x + rel.y * tangent.y;
                        let d = rel.x * outward.x + rel.y * outward.y;
                        let phi = (d / s_info.allowance) * s_info.angle;
                        let out3 = canon[1] * outward.x + canon[2] * outward.y;
                        let p_base = base_pt(Vec2::new(p0.x + tangent.x * s, p0.y + tangent.y * s));
                        let (sp, cp) = libm::sincos(phi);
                        p_base + up * s_info.radius + out3 * (r * sp) - up * (r * cp)
                    }
                    StripGeom::Arc { center, r_base, sense, .. } => {
                        let rel = Vec2::new(q.x - center.x, q.y - center.y);
                        let dist = libm::hypot(rel.x, rel.y);
                        let d = sense * (dist - r_base);
                        let phi = (d / s_info.allowance) * s_info.angle;
                        let radial2 = Vec2::new(rel.x / dist, rel.y / dist);
                        let radial3 = canon[1] * radial2.x + canon[2] * radial2.y;
                        let (sp, cp) = libm::sincos(phi);
                        base_pt(center) + radial3 * (r_base + sense * r * sp) + up * (s_info.radius - r * cp)
                    }
                }
            }
            RegionId::Wall(i) => {
                let s_info = &self.strips[i];
                let is_inner = is_face_side == s_info.inner_is_selected;
                let r = if is_inner { s_info.radius } else { s_info.radius + flange.thickness };
                let up = if s_info.inner_is_selected { canon[3] } else { -canon[3] };
                let base_pt = |q2: Vec2| {
                    let p = from_2d(canon, q2);
                    if s_info.inner_is_selected { p } else { p - canon[3] * flange.thickness }
                };
                match s_info.geom {
                    StripGeom::Straight { p0, tangent, outward, .. } => {
                        let rel = Vec2::new(q.x - p0.x, q.y - p0.y);
                        let s = rel.x * tangent.x + rel.y * tangent.y;
                        let d = rel.x * outward.x + rel.y * outward.y;
                        let h = d - s_info.allowance;
                        let out3 = canon[1] * outward.x + canon[2] * outward.y;
                        let (sa, ca) = libm::sincos(s_info.angle);
                        let out_at_wall = out3 * sa - up * ca;
                        let along = out3 * ca + up * sa;
                        let p_base = base_pt(Vec2::new(p0.x + tangent.x * s, p0.y + tangent.y * s));
                        p_base + up * s_info.radius + out_at_wall * r + along * h
                    }
                    StripGeom::Arc { center, r_base, sense, .. } => {
                        let rel = Vec2::new(q.x - center.x, q.y - center.y);
                        let dist = libm::hypot(rel.x, rel.y);
                        let d = sense * (dist - r_base);
                        let h = d - s_info.allowance;
                        let (sa, ca) = libm::sincos(s_info.angle);
                        let radial2 = Vec2::new(rel.x / dist, rel.y / dist);
                        let radial3 = canon[1] * radial2.x + canon[2] * radial2.y;
                        base_pt(center) + radial3 * (r_base + sense * (r * sa + h * ca)) + up * (s_info.radius - r * ca + h * sa)
                    }
                }
            }
            RegionId::Span(i, k) => {
                let s_info = &self.strips[i];
                let slice = &s_info.spans[k];
                match s_info.geom {
                    StripGeom::Straight { p0, tangent, outward, .. } => {
                        let rel = Vec2::new(q.x - p0.x, q.y - p0.y);
                        let s = rel.x * tangent.x + rel.y * tangent.y;
                        let d = rel.x * outward.x + rel.y * outward.y;
                        let (u, v, _, _) = eval_span_uv(slice.span, d, slice.d0, slice.d1, is_face_side);
                        let out3 = canon[1] * outward.x + canon[2] * outward.y;
                        from_2d(canon, Vec2::new(p0.x + tangent.x * s, p0.y + tangent.y * s)) + out3 * u + canon[3] * v
                    }
                    StripGeom::Arc { center, r_base, sense, .. } => {
                        let rel = Vec2::new(q.x - center.x, q.y - center.y);
                        let dist = libm::hypot(rel.x, rel.y);
                        let d = sense * (dist - r_base);
                        let (u, v, _, _) = eval_span_uv(slice.span, d, slice.d0, slice.d1, is_face_side);
                        let radial2 = Vec2::new(rel.x / dist, rel.y / dist);
                        let radial3 = canon[1] * radial2.x + canon[2] * radial2.y;
                        from_2d(canon, center) + radial3 * (r_base + sense * u) + canon[3] * v
                    }
                }
            }
        }
    }

    fn map_deriv_3d(&self, flange: &PathFlange, canon: &[Vec3; 4], region: RegionId, q: Vec2, dq: Vec2, is_face_side: bool) -> Vec3 {
        match region {
            RegionId::Panel | RegionId::Thickness(_) => canon[1] * dq.x + canon[2] * dq.y,
            RegionId::Bend(i) => {
                let s_info = &self.strips[i];
                let is_inner = is_face_side == s_info.inner_is_selected;
                let r = if is_inner { s_info.radius } else { s_info.radius + flange.thickness };
                let up = if s_info.inner_is_selected { canon[3] } else { -canon[3] };
                match s_info.geom {
                    StripGeom::Straight { p0, tangent, outward, .. } => {
                        let rel = Vec2::new(q.x - p0.x, q.y - p0.y);
                        let d = rel.x * outward.x + rel.y * outward.y;
                        let ds = dq.x * tangent.x + dq.y * tangent.y;
                        let dd = dq.x * outward.x + dq.y * outward.y;
                        let phi = (d / s_info.allowance) * s_info.angle;
                        let dphi = (dd / s_info.allowance) * s_info.angle;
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
                        let phi = (d / s_info.allowance) * s_info.angle;
                        let dphi = (dd / s_info.allowance) * s_info.angle;
                        let radial3 = canon[1] * radial2.x + canon[2] * radial2.y;
                        let tangent3 = canon[1] * tangent2.x + canon[2] * tangent2.y;
                        let (sp, cp) = libm::sincos(phi);
                        tangent3 * (d_theta * (r_base + sense * r * sp)) + (radial3 * (sense * cp) + up * sp) * (r * dphi)
                    }
                }
            }
            RegionId::Wall(i) => {
                let s_info = &self.strips[i];
                let is_inner = is_face_side == s_info.inner_is_selected;
                let r = if is_inner { s_info.radius } else { s_info.radius + flange.thickness };
                let up = if s_info.inner_is_selected { canon[3] } else { -canon[3] };
                match s_info.geom {
                    StripGeom::Straight { tangent, outward, .. } => {
                        let ds = dq.x * tangent.x + dq.y * tangent.y;
                        let dd = dq.x * outward.x + dq.y * outward.y;
                        let tan3 = canon[1] * tangent.x + canon[2] * tangent.y;
                        let out3 = canon[1] * outward.x + canon[2] * outward.y;
                        let (sa, ca) = libm::sincos(s_info.angle);
                        let along = out3 * ca + up * sa;
                        tan3 * ds + along * dd
                    }
                    StripGeom::Arc { center, r_base, sense, .. } => {
                        let rel = Vec2::new(q.x - center.x, q.y - center.y);
                        let dist = libm::hypot(rel.x, rel.y);
                        let radial2 = Vec2::new(rel.x / dist, rel.y / dist);
                        let tangent2 = Vec2::new(-radial2.y, radial2.x);
                        let d_dist = dq.x * radial2.x + dq.y * radial2.y;
                        let d_theta = (dq.x * tangent2.x + dq.y * tangent2.y) / dist;
                        let dd = sense * d_dist;
                        let d = sense * (dist - r_base);
                        let h = d - s_info.allowance;
                        let (sa, ca) = libm::sincos(s_info.angle);
                        let rad_3d = r_base + sense * (r * sa + h * ca);
                        let radial3 = canon[1] * radial2.x + canon[2] * radial2.y;
                        let tangent3 = canon[1] * tangent2.x + canon[2] * tangent2.y;
                        tangent3 * (d_theta * rad_3d) + (radial3 * (sense * ca) + up * sa) * dd
                    }
                }
            }
            RegionId::Span(i, k) => {
                let s_info = &self.strips[i];
                let slice = &s_info.spans[k];
                match s_info.geom {
                    StripGeom::Straight { p0, tangent, outward, .. } => {
                        let rel = Vec2::new(q.x - p0.x, q.y - p0.y);
                        let d = rel.x * outward.x + rel.y * outward.y;
                        let ds = dq.x * tangent.x + dq.y * tangent.y;
                        let dd = dq.x * outward.x + dq.y * outward.y;
                        let (_, _, du_dd, dv_dd) = eval_span_uv(slice.span, d, slice.d0, slice.d1, is_face_side);
                        let tan3 = canon[1] * tangent.x + canon[2] * tangent.y;
                        let out3 = canon[1] * outward.x + canon[2] * outward.y;
                        tan3 * ds + (out3 * du_dd + canon[3] * dv_dd) * dd
                    }
                    StripGeom::Arc { center, r_base, sense, .. } => {
                        let rel = Vec2::new(q.x - center.x, q.y - center.y);
                        let dist = libm::hypot(rel.x, rel.y);
                        let radial2 = Vec2::new(rel.x / dist, rel.y / dist);
                        let tangent2 = Vec2::new(-radial2.y, radial2.x);
                        let d_dist = dq.x * radial2.x + dq.y * radial2.y;
                        let d_theta = (dq.x * tangent2.x + dq.y * tangent2.y) / dist;
                        let dd = sense * d_dist;
                        let d = sense * (dist - r_base);
                        let (u, _, du_dd, dv_dd) = eval_span_uv(slice.span, d, slice.d0, slice.d1, is_face_side);
                        let radial3 = canon[1] * radial2.x + canon[2] * radial2.y;
                        let tangent3 = canon[1] * tangent2.x + canon[2] * tangent2.y;
                        tangent3 * (d_theta * (r_base + sense * u)) + (radial3 * (sense * du_dd) + canon[3] * dv_dd) * dd
                    }
                }
            }
        }
    }
}

pub(super) fn eval_span_uv(span: super::profile::ProfileSpan, d: f64, d0: f64, d1: f64, is_face_side: bool) -> (f64, f64, f64, f64) {
    let span_len = (d1 - d0).max(1e-12);
    let t = ((d - d0) / span_len).clamp(0.0, 1.0);
    match span {
        super::profile::ProfileSpan::Bend { center, r_top, r_bot, angle0, angle1 } => {
            let r = if is_face_side { r_top } else { r_bot };
            let up = angle1 > angle0;
            let phi = angle0 + (angle1 - angle0) * t;
            let dphi_dd = (angle1 - angle0) / span_len;
            let (sp, cp) = libm::sincos(phi);
            let u = center.x + if up { r * sp } else { -r * sp };
            let v = center.y + if up { -r * cp } else { r * cp };
            let du_dd = (if up { r * cp } else { -r * cp }) * dphi_dd;
            let dv_dd = (if up { r * sp } else { -r * sp }) * dphi_dd;
            (u, v, du_dd, dv_dd)
        }
        super::profile::ProfileSpan::Flat { top, bot, .. } => {
            let [p0, p1] = if is_face_side { top } else { bot };
            let u = p0.x + (p1.x - p0.x) * t;
            let v = p0.y + (p1.y - p0.y) * t;
            let du_dd = (p1.x - p0.x) / span_len;
            let dv_dd = (p1.y - p0.y) / span_len;
            (u, v, du_dd, dv_dd)
        }
    }
}

pub(crate) fn sample_edge_points(edge: FlatCutEdge, steps: usize) -> Vec<Vec2> {
    (0..=steps).map(|k| eval_edge(edge, k as f64 / steps as f64).0).collect()
}

pub(super) fn eval_edge(edge: FlatCutEdge, t: f64) -> (Vec2, Vec2) {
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

pub(super) fn arc_sweep(center: Vec2, a: Vec2, b: Vec2, ccw: bool) -> f64 {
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

pub(super) fn carrier_of(edge: FlatCutEdge) -> Carrier {
    match edge.arc {
        Some((center, _)) => Carrier::Circle(center, libm::hypot(edge.ends[0].x - center.x, edge.ends[0].y - center.y)),
        None => Carrier::Line(edge.ends[0], edge.ends[1]),
    }
}

pub(super) fn edge_param(edge: FlatCutEdge, p: Vec2) -> Option<f64> {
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

pub(super) fn loop_to_profile(edges: &[FlatCutEdge]) -> ProfileLoop {
    ProfileLoop {
        points: edges.iter().map(|e| e.ends[0]).collect(),
        arcs: edges.iter().map(|e| e.arc.map(|(center, ccw)| ProfileArc { center, ccw })).collect(),
        vertices: Vec::new(),
        sides: Vec::new(),
    }
}

pub(super) fn reverse_edges(edges: &[FlatCutEdge]) -> Vec<FlatCutEdge> {
    edges.iter().rev().map(|e| FlatCutEdge { ends: [e.ends[1], e.ends[0]], arc: e.arc.map(|(c, ccw)| (c, !ccw)) }).collect()
}

pub(super) fn split_edge_at(edge: FlatCutEdge, ts: &[f64]) -> Vec<FlatCutEdge> {
    let mut pts = Vec::with_capacity(ts.len() + 2);
    pts.push(edge.ends[0]);
    for &t in ts {
        pts.push(eval_edge(edge, t).0);
    }
    pts.push(edge.ends[1]);
    pts.windows(2).map(|w| FlatCutEdge { ends: [w[0], w[1]], arc: edge.arc }).collect()
}

pub(crate) fn cut_path_flange(flange: &PathFlange, feature: TopoId, sketch: &Placed) -> Result<PathFlange, BrepError> {
    cut_path_flange_with_lines(flange, feature, sketch, Some(sketch), &[], 0.0)
}

pub(crate) fn cut_path_flange_with_lines(
    flange: &PathFlange,
    feature: TopoId,
    sketch: &Placed,
    closed: Option<&Placed>,
    chains: &[(String, Vec<ChainPiece>)],
    kerf: f64,
) -> Result<PathFlange, BrepError> {
    if let Some(rim) = &flange.rim_base {
        return super::cyl_cut::cut_cyl_rim_flange(flange, rim, feature, sketch, closed, chains, kerf);
    }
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

    // Build internal seams and outer blank boundary (with outer seam records).
    let mut seams = build_seams(&layout);
    let (panel_edges, outer_blank_edges, outer_seams) = build_panel_and_outer(flange, &canon, &layout)?;
    seams.extend(outer_seams);

    // Convert sketch profile loops and open-chain line cuts into canonical 2D CCW loops.
    let flip_ccw = sketch.frame[3].dot(canon[3]) < 0.0;
    let to_canon = |p2: Vec2| {
        let p3 = sketch.frame[0] + sketch.frame[1] * p2.x + sketch.frame[2] * p2.y;
        to_2d(&canon, p3)
    };
    let mut raw_loops: Vec<Vec<FlatCutEdge>> = Vec::new();
    let push_profile = |raw_loops: &mut Vec<Vec<FlatCutEdge>>, ring: &ProfileLoop| {
        let n = ring.points.len();
        let mut edges = Vec::with_capacity(n);
        for i in 0..n {
            let a = ring.points[i];
            let b = ring.points[(i + 1) % n];
            let arc = ring.arcs[i].map(|arc| (arc.center, arc.ccw));
            edges.push(FlatCutEdge { ends: [a, b], arc });
        }
        if loop_to_profile(&edges).area() < 0.0 {
            edges = reverse_edges(&edges);
        }
        raw_loops.push(edges);
    };
    if let Some(closed_sketch) = closed {
        for f in &profile_loops(feature, closed_sketch)? {
            let n = f.ring.points.len();
            let mut edges = Vec::with_capacity(n);
            for i in 0..n {
                let a = to_canon(f.ring.points[i]);
                let b = to_canon(f.ring.points[(i + 1) % n]);
                let arc = f.ring.arcs[i].map(|arc| (to_canon(arc.center), if flip_ccw { !arc.ccw } else { arc.ccw }));
                edges.push(FlatCutEdge { ends: [a, b], arc });
            }
            if loop_to_profile(&edges).area() < 0.0 {
                edges = reverse_edges(&edges);
            }
            raw_loops.push(edges);
        }
    }
    if !chains.is_empty() {
        let mapped_chains: Vec<(&str, Vec<ChainPiece>)> = chains
            .iter()
            .map(|(name, pieces)| {
                let mapped = pieces
                    .iter()
                    .map(|c| ChainPiece {
                        from: to_canon(c.from),
                        to: to_canon(c.to),
                        arc: c.arc.map(|a| ProfileArc { center: to_canon(a.center), ccw: if flip_ccw { !a.ccw } else { a.ccw } }),
                    })
                    .collect();
                (name.as_str(), mapped)
            })
            .collect();
        let mut slot_edges: Vec<[Vec2; 2]> = seams.iter().filter(|(_, e)| e.arc.is_none()).map(|(_, e)| e.ends).collect();
        for &(_, e) in &seams {
            let Some((center, _)) = e.arc else { continue };
            for (_, pieces) in &mapped_chains {
                let Some(last) = pieces.last() else { continue };
                for p in [pieces[0].from, last.to] {
                    if edge_param(e, p).is_some() {
                        let t = unit2(Vec2::new(-(p.y - center.y), p.x - center.x));
                        slot_edges.push([Vec2::new(p.x - t.x, p.y - t.y), Vec2::new(p.x + t.x, p.y + t.y)]);
                    }
                }
            }
        }
        for (name, pieces) in mapped_chains {
            let ring = crate::bent::slot(feature, name, pieces, kerf, &slot_edges)?;
            push_profile(&mut raw_loops, &ring);
        }
    }

    // Check against existing cuts.
    for lp in &raw_loops {
        for &e in lp {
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

    if all_in_panel && !touches_any_seam && chains.is_empty() && !flange.closed && flange.profile_spans.is_empty() {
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

    // Intersect cut loops with all internal and outer seams, keeping sub-segments inside the blank.
    let outer_prof = loop_to_profile(&outer_blank_edges);
    let mut cut_sub_edges: Vec<(RegionId, FlatCutEdge)> = Vec::new();
    let mut seam_crossings: BTreeMap<SeamId, Vec<(f64, Vec2)>> = BTreeMap::new();
    let mut loop_records = Vec::with_capacity(raw_loops.len());

    for lp in raw_loops {
        let mut touches_bw = false;
        let mut any_inside = false;
        for &e in &lp {
            let mut ts = Vec::new();
            for &(seam_id, seam_edge) in &seams {
                for pt in crossings(carrier_of(e), carrier_of(seam_edge)) {
                    if let (Some(te), Some(ts_seam)) = (edge_param(e, pt), edge_param(seam_edge, pt)) {
                        if ts_seam <= 1e-7 || ts_seam >= 1.0 - 1e-7 {
                            return Err(BrepError::Unsupported("a path flange cut cannot pass through a seam corner".into()));
                        }
                        if te > 1e-7 && te < 1.0 - 1e-7 {
                            ts.push(te);
                        }
                        seam_crossings.entry(seam_id).or_default().push((ts_seam, pt));
                    }
                }
            }
            ts.sort_by(f64::total_cmp);
            ts.dedup_by(|a, b| (*a - *b).abs() < 1e-7);
            for sub in split_edge_at(e, &ts) {
                let mid = eval_edge(sub, 0.5).0;
                if outer_prof.winding(mid) == 0 {
                    continue;
                }
                any_inside = true;
                let reg = classify_point(&layout, mid);
                if reg != RegionId::Panel {
                    touches_bw = true;
                }
                cut_sub_edges.push((reg, sub));
            }
        }
        if !any_inside {
            return Err(BrepError::Degenerate("the cut lies outside the blank".into()));
        }
        loop_records.push(FlatCutLoop { edges: lp, touches_bend_or_wall: touches_bw });
    }

    let (body, new_aliases) = build_cut_body(flange, feature, &canon, &layout, &seams, &seam_crossings, &cut_sub_edges, &loop_records)?;
    let mut out = flange.with_body(body, flange.straight.clone());
    out.cuts.push(PathCut { feature, k_factor: k, loops: loop_records });
    out.face_aliases.extend(new_aliases);
    Ok(out)
}

pub(super) fn edges_touch(a: FlatCutEdge, b: FlatCutEdge) -> bool {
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
    let mut seams = Vec::with_capacity(2 * n + 2 * layout.path_count);
    let pt_at = |base: Vec2, out: Vec2, d: f64| Vec2::new(base.x + out.x * d, base.y + out.y * d);
    let start_ix = usize::from(!layout.closed);
    for (i, s) in layout.strips.iter().enumerate() {
        let arc_of = match s.geom {
            StripGeom::Straight { .. } => None,
            StripGeom::Arc { center, ccw, .. } => Some((center, ccw)),
        };
        if s.spans.is_empty() {
            seams.push((SeamId::PanelBend(i), FlatCutEdge { ends: [s.p0, s.p1], arc: arc_of }));
            seams
                .push((SeamId::BendWall(i), FlatCutEdge { ends: [pt_at(s.p0, s.out0, s.allowance), pt_at(s.p1, s.out1, s.allowance)], arc: arc_of }));
        } else {
            for (k, slice) in s.spans.iter().enumerate() {
                seams.push((
                    SeamId::SpanBoundary(i, k),
                    FlatCutEdge { ends: [pt_at(s.p0, s.out0, slice.d0), pt_at(s.p1, s.out1, slice.d0)], arc: arc_of },
                ));
            }
        }
    }
    for (i, s) in layout.strips[..layout.path_count].iter().enumerate().skip(start_ix) {
        if s.spans.is_empty() {
            seams.push((SeamId::StationBend(i), FlatCutEdge { ends: [s.p0, pt_at(s.p0, s.out0, s.allowance)], arc: None }));
            seams.push((SeamId::StationWall(i), FlatCutEdge { ends: [pt_at(s.p0, s.out0, s.allowance), pt_at(s.p0, s.out0, s.width)], arc: None }));
        } else {
            for (k, slice) in s.spans.iter().enumerate() {
                seams.push((
                    SeamId::StationSpan(i, k),
                    FlatCutEdge { ends: [pt_at(s.p0, s.out0, slice.d0), pt_at(s.p0, s.out0, slice.d1)], arc: None },
                ));
            }
        }
    }
    seams
}

type PanelAndOuter = (Vec<FlatCutEdge>, Vec<FlatCutEdge>, Vec<(SeamId, FlatCutEdge)>);

fn build_panel_and_outer(flange: &PathFlange, canon: &[Vec3; 4], layout: &StripLayout) -> Result<PanelAndOuter, BrepError> {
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
        let wall_fid = body.faces()[body.loops()[half(half(h).twin).loop_ix as usize].face as usize].id;
        panel_edges.push(fe);
        if in_path {
            if !flange.path.contains(&e.id) {
                in_path = false;
                rest.push((e.id, fe, wall_fid));
            }
        } else {
            rest.push((e.id, fe, wall_fid));
        }
        h = next;
        if h == start {
            break;
        }
    }
    let pt_at = |base: Vec2, out: Vec2, d: f64| Vec2::new(base.x + out.x * d, base.y + out.y * d);
    let mut outer = Vec::new();
    let mut outer_seams = Vec::new();
    let first = &layout.strips[0];
    let cap_face_at = |strip_ix: usize, pt3: Vec3| -> TopoId {
        let s = &layout.strips[strip_ix];
        let bend_fid = s.bend_faces[usize::from(!s.inner_is_selected)];
        if let Ok(b_ix) = body.faces().binary_search_by_key(&bend_fid, |f| f.id) {
            for l in body.face_loops(b_ix as Ix) {
                for hx in body.loop_half_edges(l) {
                    let p0 = body.point(half(hx).origin);
                    let p1 = body.point(half(half(hx).twin).origin);
                    let d0 = p0 - pt3;
                    let d1 = p1 - pt3;
                    if d0.dot(d0) < 1e-12 || d1.dot(d1) < 1e-12 {
                        let nb = body.faces()[body.loops()[half(half(hx).twin).loop_ix as usize].face as usize].id;
                        if nb != flange.face && Some(nb) != flange.opposite && !layout.strips.iter().any(|st| st.bend_faces.contains(&nb)) {
                            return nb;
                        }
                    }
                }
            }
        }
        TopoId(0)
    };
    if !flange.closed {
        let cap0 = cap_face_at(0, from_2d(canon, first.p0));
        outer.push(FlatCutEdge { ends: [first.p0, pt_at(first.p0, first.out0, first.width)], arc: None });
        if cap0 != TopoId(0) {
            outer_seams.push((SeamId::EndCap(0, cap0), FlatCutEdge { ends: [first.p0, pt_at(first.p0, first.out0, first.allowance)], arc: None }));
            outer_seams.push((
                SeamId::EndCap(1, cap0),
                FlatCutEdge { ends: [pt_at(first.p0, first.out0, first.allowance), pt_at(first.p0, first.out0, first.width)], arc: None },
            ));
        }
    }
    for (i, s) in layout.strips[..layout.path_count].iter().enumerate() {
        let arc = match s.geom {
            StripGeom::Straight { .. } => None,
            StripGeom::Arc { center, ccw, .. } => Some((center, ccw)),
        };
        let rim = FlatCutEdge { ends: [pt_at(s.p0, s.out0, s.width), pt_at(s.p1, s.out1, s.width)], arc };
        let tip_id = if flange.profile_spans.is_empty() {
            TopoId::derive("path_flange.face").id(flange.feature).id(s.edge_id).index(2).finish()
        } else {
            TopoId::derive("path_flange.tip").id(flange.feature).id(s.edge_id).index(0).finish()
        };
        outer.push(rim);
        outer_seams.push((SeamId::Rim(i, tip_id), rim));
    }
    if !flange.closed {
        let last = &layout.strips[layout.path_count - 1];
        let cap1 = cap_face_at(layout.path_count - 1, from_2d(canon, last.p1));
        outer.push(FlatCutEdge { ends: [pt_at(last.p1, last.out1, last.width), last.p1], arc: None });
        if cap1 != TopoId(0) {
            let last_ix = layout.path_count - 1;
            outer_seams
                .push((SeamId::EndCap(2 * last_ix + 2, cap1), FlatCutEdge { ends: [last.p1, pt_at(last.p1, last.out1, last.allowance)], arc: None }));
            outer_seams.push((
                SeamId::EndCap(2 * last_ix + 3, cap1),
                FlatCutEdge { ends: [pt_at(last.p1, last.out1, last.allowance), pt_at(last.p1, last.out1, last.width)], arc: None },
            ));
        }
    }
    for (eid, fe, wall_fid) in rest {
        if let Some((offset, s)) = layout.strips[layout.path_count..].iter().enumerate().find(|(_, s)| s.edge_id == eid) {
            let strip_ix = layout.path_count + offset;
            let f = &flange.straight[offset];
            let tip_id = TopoId::derive("flange.end").id(f.feature).id(f.key).index(0).finish();
            let far0 = pt_at(fe.ends[0], s.out0, s.width);
            let far1 = pt_at(fe.ends[1], s.out0, s.width);
            let rim = FlatCutEdge { ends: [far0, far1], arc: None };
            outer.push(FlatCutEdge { ends: [fe.ends[0], far0], arc: None });
            outer.push(rim);
            outer.push(FlatCutEdge { ends: [far1, fe.ends[1]], arc: None });
            outer_seams.push((SeamId::Rim(strip_ix, tip_id), rim));
        } else {
            outer.push(fe);
            outer_seams.push((SeamId::PanelEdge(eid, wall_fid), fe));
        }
    }
    Ok((panel_edges, outer, outer_seams))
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
) -> Result<(Body, Vec<(TopoId, TopoId)>), BrepError> {
    let body = &flange.body;
    let role = |tag, a: TopoId, b: u64| TopoId::derive(tag).id(feature).id(a).index(b).finish();

    let mut vertices: Vec<Vertex> = body.vertices().to_vec();
    let mut new_curves: Vec<CurveSpec> = Vec::new();
    let mut wall_faces: Vec<FaceSpec> = Vec::new();

    let opp = flange.opposite.ok_or_else(|| BrepError::Unsupported("path flange cut needs an opposite panel face".into()))?;
    // Map each `(RegionId, is_face_side)` to its original base face ID in `body`.
    let face_id_of = |reg: RegionId, is_face_side: bool| -> TopoId {
        match reg {
            RegionId::Panel => {
                if is_face_side {
                    flange.face
                } else {
                    opp
                }
            }
            RegionId::Bend(i) => {
                let s = &layout.strips[i];
                let is_inner = is_face_side == s.inner_is_selected;
                s.bend_faces[usize::from(!is_inner)]
            }
            RegionId::Wall(i) => {
                let s = &layout.strips[i];
                let is_inner = is_face_side == s.inner_is_selected;
                s.wall_faces[usize::from(!is_inner)]
            }
            RegionId::Span(i, k) => layout.strips[i].spans[k].faces[usize::from(!is_face_side)],
            RegionId::Thickness(wf_id) => wf_id,
        }
    };

    let mut face_to_region: BTreeMap<TopoId, (RegionId, bool)> = BTreeMap::new();
    let mut base_to_orig: BTreeMap<TopoId, TopoId> = BTreeMap::new();
    for reg in std::iter::once(RegionId::Panel)
        .chain((0..layout.strips.len()).map(RegionId::Bend))
        .chain((0..layout.strips.len()).map(RegionId::Wall))
        .chain(layout.strips.iter().enumerate().flat_map(|(i, s)| (0..s.spans.len()).map(move |k| RegionId::Span(i, k))))
    {
        for is_face_side in [true, false] {
            let fid = face_id_of(reg, is_face_side);
            face_to_region.insert(fid, (reg, is_face_side));
            base_to_orig.insert(fid, fid);
        }
    }
    for &(seam_id, _) in seams {
        let (_, reg_b) = seam_regions(seam_id, layout);
        if let RegionId::Thickness(wf_id) = reg_b {
            face_to_region.insert(wf_id, (reg_b, true));
            base_to_orig.insert(wf_id, wf_id);
        }
    }
    for &(alias, orig) in &flange.face_aliases {
        if let Some(&reg) = face_to_region.get(&orig) {
            face_to_region.insert(alias, reg);
            base_to_orig.insert(alias, orig);
        }
    }
    let region_faces = |reg: RegionId, is_face_side: bool| -> Vec<TopoId> {
        let side_match = if matches!(reg, RegionId::Thickness(_)) { true } else { is_face_side };
        body.faces().iter().filter(|f| face_to_region.get(&f.id) == Some(&(reg, side_match))).map(|f| f.id).collect()
    };

    let seam_edge_map = find_seam_edges(flange, body, canon, layout, seams, &region_faces)?;

    let mut split_edge_replacements: BTreeMap<(TopoId, TopoId), Vec<[TopoId; 2]>> = BTreeMap::new();
    let loop_profs: Vec<ProfileLoop> = loop_records.iter().map(|l| loop_to_profile(&l.edges)).collect();
    let point_inside_any_cut = |p: Vec2| loop_profs.iter().any(|lp| lp.winding(p) != 0);

    let mut seam_crossing_verts: BTreeMap<SeamId, Vec<(f64, TopoId, TopoId)>> = BTreeMap::new();
    let mut affected_faces: BTreeSet<TopoId> = BTreeSet::new();
    let mut thickness_bridges: BTreeMap<TopoId, Vec<(TopoId, TopoId)>> = BTreeMap::new();

    for (seam_ix, &(seam_id, seam_edge)) in seams.iter().enumerate() {
        let mut sorted = seam_crossings.get(&seam_id).cloned().unwrap_or_default();
        sorted.sort_by(|a, b| a.0.total_cmp(&b.0));
        sorted.dedup_by(|a, b| (a.0 - b.0).abs() < 1e-7);
        let region_for_eval = match seam_id {
            SeamId::PanelBend(_) | SeamId::PanelEdge(..) | SeamId::SpanBoundary(_, 0) => RegionId::Panel,
            SeamId::BendWall(i) | SeamId::StationBend(i) => RegionId::Bend(i),
            SeamId::StationWall(i) => RegionId::Wall(i),
            SeamId::SpanBoundary(i, k) | SeamId::StationSpan(i, k) => RegionId::Span(i, k),
            SeamId::Rim(i, _) => {
                if layout.strips[i].spans.is_empty() {
                    RegionId::Wall(i)
                } else {
                    RegionId::Span(i, layout.strips[i].spans.len() - 1)
                }
            }
            SeamId::EndCap(k, _) => {
                if k % 2 == 0 {
                    RegionId::Bend(k / 2)
                } else {
                    RegionId::Wall(k / 2)
                }
            }
        };
        let mut v_list = Vec::with_capacity(sorted.len());
        for (idx, &(t, pt2)) in sorted.iter().enumerate() {
            let p_top = layout.map_point_3d(flange, canon, region_for_eval, pt2, true);
            let p_bot = layout.map_point_3d(flange, canon, region_for_eval, pt2, false);
            let id_top = role("path_flange.cut_seam_v", feature, ((seam_ix as u64) << 20) | ((idx as u64) << 1));
            let id_bot = role("path_flange.cut_seam_v", feature, ((seam_ix as u64) << 20) | ((idx as u64) << 1) | 1);
            vertices.push(Vertex { id: id_top, point: p_top });
            vertices.push(Vertex { id: id_bot, point: p_bot });
            v_list.push((t, id_top, id_bot));
        }
        if !v_list.is_empty() {
            seam_crossing_verts.insert(seam_id, v_list.clone());
        }

        let Some(sub_edges) = seam_edge_map.get(&seam_id) else {
            if !v_list.is_empty() {
                return Err(BrepError::Unsupported("seam edge not found for cut".into()));
            }
            continue;
        };
        for sub in sub_edges {
            let inside_crossings: Vec<_> = v_list.iter().copied().filter(|&(t, _, _)| t > sub.t0 + 1e-7 && t < sub.t1 - 1e-7).collect();
            let mut chain_top = vec![sub.top_a];
            let mut chain_bot = vec![sub.bot_a];
            let mut ts = vec![sub.t0];
            for &(t, vt, vb) in &inside_crossings {
                chain_top.push(vt);
                chain_bot.push(vb);
                ts.push(t);
            }
            chain_top.push(sub.top_b);
            chain_bot.push(sub.bot_b);
            ts.push(sub.t1);

            let mut kept_top = Vec::new();
            let mut kept_bot = Vec::new();
            let mut sub_curves = Vec::new();
            let mut first_dropped = false;
            let mut last_dropped = false;
            for w in 0..ts.len() - 1 {
                let mid_t = 0.5 * (ts[w] + ts[w + 1]);
                let mid_pt = eval_edge(seam_edge, mid_t).0;
                if !point_inside_any_cut(mid_pt) {
                    kept_top.push([chain_top[w], chain_top[w + 1]]);
                    kept_bot.push([chain_bot[w], chain_bot[w + 1]]);
                    if let Some(c) = sub.curve_top {
                        sub_curves.push(CurveSpec { from: chain_top[w], to: chain_top[w + 1], curve: c });
                    }
                    if let Some(c) = sub.curve_bot {
                        sub_curves.push(CurveSpec { from: chain_bot[w], to: chain_bot[w + 1], curve: c });
                    }
                } else {
                    if w == 0 {
                        first_dropped = true;
                    }
                    if w == ts.len() - 2 {
                        last_dropped = true;
                    }
                }
            }
            if !inside_crossings.is_empty() || kept_top.len() != 1 {
                new_curves.extend(sub_curves);
                split_edge_replacements.insert((sub.top_a, sub.top_b), kept_top.clone());
                split_edge_replacements.insert((sub.top_b, sub.top_a), kept_top.iter().rev().map(|&[a, b]| [b, a]).collect());
                split_edge_replacements.insert((sub.bot_a, sub.bot_b), kept_bot.clone());
                split_edge_replacements.insert((sub.bot_b, sub.bot_a), kept_bot.iter().rev().map(|&[a, b]| [b, a]).collect());
                let (reg_a, reg_b) = seam_regions(seam_id, layout);
                affected_faces.extend(region_faces(reg_a, true));
                affected_faces.extend(region_faces(reg_a, false));
                affected_faces.extend(region_faces(reg_b, true));
                affected_faces.extend(region_faces(reg_b, false));
                if let RegionId::Thickness(wf_id) = reg_b {
                    if first_dropped && point_inside_any_cut(eval_edge(seam_edge, sub.t0).0) {
                        split_edge_replacements.insert((sub.top_a, sub.bot_a), Vec::new());
                        split_edge_replacements.insert((sub.bot_a, sub.top_a), Vec::new());
                    }
                    if last_dropped && point_inside_any_cut(eval_edge(seam_edge, sub.t1).0) {
                        split_edge_replacements.insert((sub.top_b, sub.bot_b), Vec::new());
                        split_edge_replacements.insert((sub.bot_b, sub.top_b), Vec::new());
                    }
                    let entry = thickness_bridges.entry(wf_id).or_default();
                    for &(_, vt, vb) in &inside_crossings {
                        entry.push((vt, vb));
                    }
                }
            }
        }
    }

    let mut pt_verts: Vec<(Vec2, TopoId, TopoId)> = Vec::new();
    for (&seam_id, v_list) in &seam_crossing_verts {
        let seam_edge = seams.iter().find(|(id, _)| *id == seam_id).ok_or_else(|| BrepError::LostReference("seam edge".into()))?.1;
        for &(t, vt, vb) in v_list {
            pt_verts.push((eval_edge(seam_edge, t).0, vt, vb));
        }
    }
    let mut next_v_ix = 0u64;
    let mut get_or_make_vert = |pt: Vec2, region: RegionId, vertices: &mut Vec<Vertex>| -> (TopoId, TopoId) {
        if let Some(&(_, vt, vb)) = pt_verts.iter().find(|(p, _, _)| libm::hypot(p.x - pt.x, p.y - pt.y) < 1e-6) {
            return (vt, vb);
        }
        let idx = next_v_ix;
        next_v_ix += 1;
        let vt = role("path_flange.cut_v", feature, idx << 1);
        let vb = role("path_flange.cut_v", feature, (idx << 1) | 1);
        vertices.push(Vertex { id: vt, point: layout.map_point_3d(flange, canon, region, pt, true) });
        vertices.push(Vertex { id: vb, point: layout.map_point_3d(flange, canon, region, pt, false) });
        pt_verts.push((pt, vt, vb));
        (vt, vb)
    };

    let mut region_cut_edges: BTreeMap<(RegionId, bool), Vec<[TopoId; 2]>> = BTreeMap::new();
    let mut wall_ix = 0u64;

    for &(region, edge) in cut_sub_edges {
        let m = match region {
            RegionId::Panel => {
                edge.arc.map_or(1, |(c, ccw)| (arc_sweep(c, edge.ends[0], edge.ends[1], ccw).abs() / FRAC_PI_6).ceil().max(2.0) as usize)
            }
            _ => {
                let arc_steps =
                    edge.arc.map_or(1, |(c, ccw)| (arc_sweep(c, edge.ends[0], edge.ends[1], ccw).abs() / FRAC_PI_6).ceil().max(1.0) as usize);
                let bend_steps = match region {
                    RegionId::Bend(_) => 4,
                    RegionId::Span(i, k) if matches!(layout.strips[i].spans[k].span, super::profile::ProfileSpan::Bend { .. }) => 4,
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
            // `raw_loops` is CCW in canonical 2D.
            // On `flange.face` (`is_face_side = true`), a hole loop runs CW (`vb_top -> va_top`).
            // On `flange.opposite` (`is_face_side = false`), a hole loop runs CCW (`va_bot -> vb_bot`).
            let (va_top, va_bot) = get_or_make_vert(q_a, region, &mut vertices);
            let (vb_top, vb_bot) = get_or_make_vert(q_b, region, &mut vertices);
            region_cut_edges.entry((region, true)).or_default().push([vb_top, va_top]);
            region_cut_edges.entry((region, false)).or_default().push([va_bot, vb_bot]);

            let find_pt = |id: TopoId| -> Result<Vec3, BrepError> {
                vertices.iter().find(|v| v.id == id).map(|v| v.point).ok_or_else(|| BrepError::LostReference("cut vertex".into()))
            };
            let p_top_a = find_pt(va_top)?;
            let p_top_b = find_pt(vb_top)?;
            let p_bot_a = find_pt(va_bot)?;
            let p_bot_b = find_pt(vb_bot)?;

            let idx = wall_ix;
            wall_ix += 1;
            let wall_id = role("path_flange.cut_wall", feature, idx);

            if region == RegionId::Panel || matches!(region, RegionId::Wall(i) if matches!(layout.strips[i].geom, StripGeom::Straight { .. })) {
                if let Some((center2, _)) = edge.arc {
                    let axis = match region {
                        RegionId::Panel => canon[3],
                        RegionId::Wall(i) => {
                            let s = &layout.strips[i];
                            let StripGeom::Straight { outward, .. } = s.geom else { unreachable!() };
                            let out3 = canon[1] * outward.x + canon[2] * outward.y;
                            let up = if s.inner_is_selected { canon[3] } else { -canon[3] };
                            let (sa, ca) = libm::sincos(s.angle);
                            out3 * sa - up * ca
                        }
                        RegionId::Bend(_) | RegionId::Span(..) | RegionId::Thickness(_) => unreachable!(),
                    };
                    let c_top = layout.map_point_3d(flange, canon, region, center2, true);
                    let c_bot = layout.map_point_3d(flange, canon, region, center2, false);
                    let rad = libm::hypot(q_a.x - center2.x, q_a.y - center2.y);
                    let same_sense = (p_top_a - c_top).cross(p_top_b - c_top).dot(axis) > 0.0;
                    let arc_axis = if same_sense { axis } else { -axis };
                    let wall_normal = (p_top_b - p_top_a).cross(p_bot_b - p_top_b);
                    let convex = (p_top_a - c_top).dot(wall_normal) > 0.0;
                    new_curves.push(CurveSpec { from: va_top, to: vb_top, curve: Curve::Arc(Arc { center: c_top, axis: arc_axis, radius: rad }) });
                    new_curves.push(CurveSpec { from: va_bot, to: vb_bot, curve: Curve::Arc(Arc { center: c_bot, axis: arc_axis, radius: rad }) });
                    wall_faces.push(FaceSpec {
                        id: wall_id,
                        surface: Surface::Cylinder(Cylinder { origin: c_top, axis, radius: rad, convex }),
                        loops: vec![vec![va_top, vb_top, vb_bot, va_bot]],
                    });
                } else {
                    let wall_normal = unit((p_top_b - p_top_a).cross(p_bot_b - p_top_b));
                    wall_faces.push(FaceSpec {
                        id: wall_id,
                        surface: Surface::Plane(Plane { origin: p_top_a, normal: wall_normal }),
                        loops: vec![vec![va_top, vb_top, vb_bot, va_bot]],
                    });
                }
            } else {
                let dq_a = Vec2::new(dq_a_raw.x * dt, dq_a_raw.y * dt);
                let dq_b = Vec2::new(dq_b_raw.x * dt, dq_b_raw.y * dt);
                let d_top_a = layout.map_deriv_3d(flange, canon, region, q_a, dq_a, true);
                let d_top_b = layout.map_deriv_3d(flange, canon, region, q_b, dq_b, true);
                let d_bot_a = layout.map_deriv_3d(flange, canon, region, q_a, dq_a, false);
                let d_bot_b = layout.map_deriv_3d(flange, canon, region, q_b, dq_b, false);

                let c_top = Cubic::hermite([p_top_a, p_top_b], [d_top_a, d_top_b]);
                let c_bot = Cubic::hermite([p_bot_a, p_bot_b], [d_bot_a, d_bot_b]);
                new_curves.push(CurveSpec { from: va_top, to: vb_top, curve: Curve::Cubic(c_top) });
                new_curves.push(CurveSpec { from: va_bot, to: vb_bot, curve: Curve::Cubic(c_bot) });

                let patch = Bicubic::hermite([
                    [p_top_a, d_top_a, p_bot_a - p_top_a, d_bot_a - d_top_a],
                    [p_bot_a, d_bot_a, p_bot_a - p_top_a, d_bot_a - d_top_a],
                    [p_top_b, d_top_b, p_bot_b - p_top_b, d_bot_b - d_top_b],
                    [p_bot_b, d_bot_b, p_bot_b - p_top_b, d_bot_b - d_top_b],
                ]);
                wall_faces.push(FaceSpec { id: wall_id, surface: Surface::Bicubic(patch), loops: vec![vec![va_top, vb_top, vb_bot, va_bot]] });
            }
        }
    }

    for &(reg, is_face_side) in region_cut_edges.keys() {
        affected_faces.extend(region_faces(reg, is_face_side));
    }

    type RegionGroup = (TopoId, Surface, Vec<Vec<TopoId>>);
    let mut new_aliases: Vec<(TopoId, TopoId)> = Vec::new();
    let mut faces: Vec<FaceSpec> = Vec::new();
    let mut affected_groups: BTreeMap<(RegionId, bool), RegionGroup> = BTreeMap::new();
    for f_ix in 0..body.faces().len() as Ix {
        let spec = body.face_spec(f_ix);
        if !affected_faces.contains(&spec.id) {
            faces.push(spec);
            continue;
        }
        let key = face_to_region[&spec.id];
        let entry = affected_groups.entry(key).or_insert_with(|| (spec.id, spec.surface, Vec::new()));
        entry.2.extend(spec.loops);
    }
    for ((region, is_face_side), (base_id, surface, loops)) in affected_groups {
        let orig_base_id = base_to_orig[&base_id];
        let mut directed: Vec<[TopoId; 2]> = Vec::new();
        for lp in &loops {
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
        if let Some(cuts) = region_cut_edges.get(&(region, is_face_side)) {
            directed.extend(cuts.iter().copied());
        }
        if let RegionId::Thickness(wf_id) = region
            && let Some(bridges) = thickness_bridges.get(&wf_id)
        {
            for &(vt, vb) in bridges {
                let in_vt = directed.iter().filter(|&&[_, b]| b == vt).count();
                let out_vt = directed.iter().filter(|&&[a, _]| a == vt).count();
                if in_vt > out_vt {
                    directed.push([vt, vb]);
                } else if out_vt > in_vt {
                    directed.push([vb, vt]);
                }
            }
        }
        if directed.is_empty() {
            continue;
        }
        let cycles = trace_cycles(&directed)?;
        let rebuilt = group_cycles_into_faces(
            feature,
            base_id,
            orig_base_id,
            surface,
            &cycles,
            &vertices,
            region,
            is_face_side,
            flange,
            canon,
            layout,
            &mut new_aliases,
        )?;
        faces.extend(rebuilt);
    }
    faces.extend(wall_faces);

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

    let used_verts: BTreeSet<TopoId> = faces.iter().flat_map(|f| f.loops.iter().flatten().copied()).collect();
    vertices.retain(|v| used_verts.contains(&v.id));

    Ok((build_with_curves(vertices, faces, curves)?, new_aliases))
}

fn seam_regions(seam_id: SeamId, layout: &StripLayout) -> (RegionId, RegionId) {
    let path_count = layout.path_count;
    match seam_id {
        SeamId::PanelBend(i) => (RegionId::Panel, RegionId::Bend(i)),
        SeamId::BendWall(i) => (RegionId::Bend(i), RegionId::Wall(i)),
        SeamId::StationBend(i) => (RegionId::Bend(if i == 0 { path_count - 1 } else { i - 1 }), RegionId::Bend(i)),
        SeamId::StationWall(i) => (RegionId::Wall(if i == 0 { path_count - 1 } else { i - 1 }), RegionId::Wall(i)),
        SeamId::SpanBoundary(i, 0) => (RegionId::Panel, RegionId::Span(i, 0)),
        SeamId::SpanBoundary(i, k) => (RegionId::Span(i, k - 1), RegionId::Span(i, k)),
        SeamId::StationSpan(i, k) => (RegionId::Span(if i == 0 { path_count - 1 } else { i - 1 }, k), RegionId::Span(i, k)),
        SeamId::Rim(i, wf_id) => {
            let last_reg = if layout.strips[i].spans.is_empty() { RegionId::Wall(i) } else { RegionId::Span(i, layout.strips[i].spans.len() - 1) };
            (last_reg, RegionId::Thickness(wf_id))
        }
        SeamId::PanelEdge(_, wf_id) => (RegionId::Panel, RegionId::Thickness(wf_id)),
        SeamId::EndCap(k, wf_id) => {
            let reg = if k % 2 == 0 { RegionId::Bend(k / 2) } else { RegionId::Wall(k / 2) };
            (reg, RegionId::Thickness(wf_id))
        }
    }
}

struct SeamSubEdge {
    top_a: TopoId,
    top_b: TopoId,
    bot_a: TopoId,
    bot_b: TopoId,
    t0: f64,
    t1: f64,
    curve_top: Option<Curve>,
    curve_bot: Option<Curve>,
}

fn seam_param_3d(flange: &PathFlange, canon: &[Vec3; 4], layout: &StripLayout, seam_id: SeamId, seam_edge: FlatCutEdge, p3: Vec3) -> f64 {
    match seam_id {
        SeamId::PanelBend(_) | SeamId::PanelEdge(..) => edge_param(seam_edge, to_2d(canon, p3)).unwrap_or(0.0),
        SeamId::BendWall(i) | SeamId::Rim(i, _) | SeamId::SpanBoundary(i, _) => {
            let s = &layout.strips[i];
            let q = to_2d(canon, p3);
            match s.geom {
                StripGeom::Straight { p0, tangent, len, .. } => {
                    let rel = Vec2::new(q.x - p0.x, q.y - p0.y);
                    ((rel.x * tangent.x + rel.y * tangent.y) / len).clamp(0.0, 1.0)
                }
                StripGeom::Arc { center, angle0, sweep, ccw, .. } => {
                    let ang = libm::atan2(q.y - center.y, q.x - center.x);
                    let mut da = ang - angle0;
                    if ccw {
                        da = da.rem_euclid(TAU);
                        if da > TAU - 1e-6 {
                            da = 0.0;
                        }
                    } else {
                        da = -((-da).rem_euclid(TAU));
                        if da < -TAU + 1e-6 {
                            da = 0.0;
                        }
                    }
                    (da / sweep).clamp(0.0, 1.0)
                }
            }
        }
        SeamId::StationBend(i) => {
            let s = &layout.strips[i];
            let up = if s.inner_is_selected { canon[3] } else { -canon[3] };
            let out3 = canon[1] * s.out0.x + canon[2] * s.out0.y;
            let base = if s.inner_is_selected { from_2d(canon, s.p0) } else { from_2d(canon, s.p0) - canon[3] * flange.thickness };
            let sec_center = base + up * s.radius;
            let rel = p3 - sec_center;
            let phi = libm::atan2(rel.dot(out3), -rel.dot(up));
            (phi / s.angle).clamp(0.0, 1.0)
        }
        SeamId::StationWall(i) => {
            let s = &layout.strips[i];
            let up = if s.inner_is_selected { canon[3] } else { -canon[3] };
            let out3 = canon[1] * s.out0.x + canon[2] * s.out0.y;
            let (sa, ca) = libm::sincos(s.angle);
            let along = out3 * ca + up * sa;
            let wall_start = layout.map_point_3d(flange, canon, RegionId::Wall(i), seam_edge.ends[0], true);
            let span = s.width - s.allowance;
            ((p3 - wall_start).dot(along) / span).clamp(0.0, 1.0)
        }
        SeamId::StationSpan(i, k) => {
            let s = &layout.strips[i];
            let out3 = canon[1] * s.out0.x + canon[2] * s.out0.y;
            let rel = p3 - from_2d(canon, s.p0);
            let u = rel.dot(out3);
            let v = rel.dot(canon[3]);
            match s.spans[k].span {
                super::profile::ProfileSpan::Flat { top, angle, len, .. } => {
                    let (sa, ca) = libm::sincos(angle);
                    (((u - top[0].x) * ca + (v - top[0].y) * sa) / len).clamp(0.0, 1.0)
                }
                super::profile::ProfileSpan::Bend { center, angle0, angle1, .. } => {
                    let up = angle1 > angle0;
                    let phi = if up { libm::atan2(u - center.x, -(v - center.y)) } else { libm::atan2(-(u - center.x), v - center.y) };
                    ((phi - angle0) / (angle1 - angle0)).clamp(0.0, 1.0)
                }
            }
        }
        SeamId::EndCap(k, _) => {
            let i = k / 2;
            let s = &layout.strips[i];
            let (p_end, out_end) = if k < 2 { (s.p0, s.out0) } else { (s.p1, s.out1) };
            let up = if s.inner_is_selected { canon[3] } else { -canon[3] };
            let out3 = canon[1] * out_end.x + canon[2] * out_end.y;
            if k % 2 == 0 {
                let base = if s.inner_is_selected { from_2d(canon, p_end) } else { from_2d(canon, p_end) - canon[3] * flange.thickness };
                let sec_center = base + up * s.radius;
                let rel = p3 - sec_center;
                let phi = libm::atan2(rel.dot(out3), -rel.dot(up));
                (phi / s.angle).clamp(0.0, 1.0)
            } else {
                let (sa, ca) = libm::sincos(s.angle);
                let along = out3 * ca + up * sa;
                let wall_start = layout.map_point_3d(flange, canon, RegionId::Wall(i), seam_edge.ends[0], true);
                let span = s.width - s.allowance;
                ((p3 - wall_start).dot(along) / span).clamp(0.0, 1.0)
            }
        }
    }
}

fn find_seam_edges(
    flange: &PathFlange,
    body: &Body,
    canon: &[Vec3; 4],
    layout: &StripLayout,
    seams: &[(SeamId, FlatCutEdge)],
    region_faces: &dyn Fn(RegionId, bool) -> Vec<TopoId>,
) -> Result<BTreeMap<SeamId, Vec<SeamSubEdge>>, BrepError> {
    let collect_shared = |fa_ids: &[TopoId], fb_ids: &[TopoId], seam_id: SeamId, seam_edge: FlatCutEdge, is_face_side: bool| {
        let fb_set: BTreeSet<Ix> = fb_ids.iter().filter_map(|id| body.faces().binary_search_by_key(id, |f| f.id).ok().map(|i| i as Ix)).collect();
        let mut out: Vec<(f64, f64, TopoId, TopoId, Option<Curve>)> = Vec::new();
        for fa_id in fa_ids {
            let Ok(fa_ix) = body.faces().binary_search_by_key(fa_id, |f| f.id) else {
                continue;
            };
            for l in body.face_loops(fa_ix as Ix) {
                for h in body.loop_half_edges(l) {
                    let he = &body.half_edges()[h as usize];
                    let tw = &body.half_edges()[he.twin as usize];
                    if !fb_set.contains(&body.loops()[tw.loop_ix as usize].face) {
                        continue;
                    }
                    let p0 = body.point(he.origin);
                    let p1 = body.point(tw.origin);
                    let v0 = body.vertices()[he.origin as usize].id;
                    let v1 = body.vertices()[tw.origin as usize].id;
                    let e = &body.edges()[he.edge as usize];
                    let c = body.edge_curve(e);
                    let c_fwd = if e.half == h { c } else { c.map(|cv| cv.reversed()) };
                    let t0 = seam_param_3d(flange, canon, layout, seam_id, seam_edge, p0);
                    let t1 = seam_param_3d(flange, canon, layout, seam_id, seam_edge, p1);
                    if matches!(seam_id, SeamId::StationBend(_) | SeamId::StationWall(_) | SeamId::StationSpan(..)) {
                        let reg_eval = match seam_id {
                            SeamId::StationBend(i) => RegionId::Bend(i),
                            SeamId::StationWall(i) => RegionId::Wall(i),
                            SeamId::StationSpan(i, k) => RegionId::Span(i, k),
                            _ => unreachable!(),
                        };
                        let p_exp0 = layout.map_point_3d(flange, canon, reg_eval, eval_edge(seam_edge, t0).0, is_face_side);
                        let p_exp1 = layout.map_point_3d(flange, canon, reg_eval, eval_edge(seam_edge, t1).0, is_face_side);
                        if (p0 - p_exp0).dot(p0 - p_exp0) > 1e-4 || (p1 - p_exp1).dot(p1 - p_exp1) > 1e-4 {
                            continue;
                        }
                    }
                    if t0 <= t1 {
                        out.push((t0, t1, v0, v1, c_fwd));
                    } else {
                        out.push((t1, t0, v1, v0, c_fwd.map(|cv| cv.reversed())));
                    }
                }
            }
        }
        out.sort_by(|a, b| a.0.total_cmp(&b.0));
        out
    };

    let mut map: BTreeMap<SeamId, Vec<SeamSubEdge>> = BTreeMap::new();
    for &(seam_id, seam_edge) in seams {
        let (reg_a, reg_b) = seam_regions(seam_id, layout);
        let tops = collect_shared(&region_faces(reg_a, true), &region_faces(reg_b, true), seam_id, seam_edge, true);
        let mut bots = collect_shared(&region_faces(reg_a, false), &region_faces(reg_b, false), seam_id, seam_edge, false);
        if tops.is_empty() || bots.is_empty() {
            continue;
        }
        let mut subs = Vec::new();
        for (t0, t1, top_a, top_b, curve_top) in tops {
            if let Some(pos) = bots.iter().position(|b| (b.0 - t0).abs() < 1e-4 && (b.1 - t1).abs() < 1e-4) {
                let (_, _, bot_a, bot_b, curve_bot) = bots.remove(pos);
                subs.push(SeamSubEdge { top_a, top_b, bot_a, bot_b, t0, t1, curve_top, curve_bot });
            }
        }
        if !subs.is_empty() {
            map.insert(seam_id, subs);
        }
    }
    Ok(map)
}

pub(super) fn trace_cycles(directed: &[[TopoId; 2]]) -> Result<Vec<Vec<TopoId>>, BrepError> {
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
    feature: TopoId,
    base_id: TopoId,
    orig_base_id: TopoId,
    surface: Surface,
    cycles: &[Vec<TopoId>],
    vertices: &[Vertex],
    region: RegionId,
    is_face_side: bool,
    flange: &PathFlange,
    canon: &[Vec3; 4],
    layout: &StripLayout,
    new_aliases: &mut Vec<(TopoId, TopoId)>,
) -> Result<Vec<FaceSpec>, BrepError> {
    if cycles.len() == 1 {
        return Ok(vec![FaceSpec { id: base_id, surface, loops: cycles.to_vec() }]);
    }
    let vpos = |id: TopoId| vertices.iter().find(|v| v.id == id).map(|v| v.point).unwrap_or(Vec3::ZERO);
    let project_local = |p: Vec3| -> Vec2 {
        match region {
            RegionId::Panel => to_2d(canon, p),
            RegionId::Bend(idx) | RegionId::Wall(idx) => {
                let s_info = &layout.strips[idx];
                let up = if s_info.inner_is_selected { canon[3] } else { -canon[3] };
                let z = (p - canon[0]).dot(up);
                match s_info.geom {
                    StripGeom::Straight { p0, tangent, outward, .. } => {
                        let q = to_2d(canon, p);
                        let rel = Vec2::new(q.x - p0.x, q.y - p0.y);
                        let s = rel.x * tangent.x + rel.y * tangent.y;
                        let d_out = rel.x * outward.x + rel.y * outward.y;
                        if matches!(region, RegionId::Bend(_)) {
                            let phi = libm::atan2(z - s_info.radius, d_out);
                            Vec2::new(s, phi)
                        } else {
                            let (sa, ca) = libm::sincos(s_info.angle);
                            Vec2::new(s, d_out * ca + z * sa)
                        }
                    }
                    StripGeom::Arc { center, r_base, angle0, ccw, sense, .. } => {
                        let q = to_2d(canon, p);
                        let rel = Vec2::new(q.x - center.x, q.y - center.y);
                        let mut da = libm::atan2(rel.y, rel.x) - angle0;
                        if ccw {
                            da = da.rem_euclid(TAU);
                            if da > TAU - 1e-6 {
                                da -= TAU;
                            }
                        } else {
                            da = -((-da).rem_euclid(TAU));
                            if da < -TAU + 1e-6 {
                                da += TAU;
                            }
                        }
                        let dist = libm::hypot(rel.x, rel.y);
                        if matches!(region, RegionId::Bend(_)) {
                            let phi = libm::atan2(z - s_info.radius, sense * (dist - r_base));
                            Vec2::new(da, phi)
                        } else {
                            let (sa, ca) = libm::sincos(s_info.angle);
                            Vec2::new(da, sense * (dist - r_base) * ca + z * sa)
                        }
                    }
                }
            }
            RegionId::Span(idx, span_ix) => {
                let s_info = &layout.strips[idx];
                let z = (p - canon[0]).dot(canon[3]);
                let q = to_2d(canon, p);
                let (longit, u) = match s_info.geom {
                    StripGeom::Straight { p0, tangent, outward, .. } => {
                        let rel = Vec2::new(q.x - p0.x, q.y - p0.y);
                        (rel.x * tangent.x + rel.y * tangent.y, rel.x * outward.x + rel.y * outward.y)
                    }
                    StripGeom::Arc { center, r_base, angle0, ccw, sense, .. } => {
                        let rel = Vec2::new(q.x - center.x, q.y - center.y);
                        let mut da = libm::atan2(rel.y, rel.x) - angle0;
                        if ccw {
                            da = da.rem_euclid(TAU);
                            if da > TAU - 1e-6 {
                                da -= TAU;
                            }
                        } else {
                            da = -((-da).rem_euclid(TAU));
                            if da < -TAU + 1e-6 {
                                da += TAU;
                            }
                        }
                        (da, sense * (libm::hypot(rel.x, rel.y) - r_base))
                    }
                };
                let span_t = match s_info.spans[span_ix].span {
                    super::profile::ProfileSpan::Flat { top, bot, angle, len } => {
                        let base = if is_face_side { top[0] } else { bot[0] };
                        let (sa, ca) = libm::sincos(angle);
                        ((u - base.x) * ca + (z - base.y) * sa) / len
                    }
                    super::profile::ProfileSpan::Bend { center, angle0, angle1, .. } => {
                        let up = angle1 > angle0;
                        let phi = if up { libm::atan2(u - center.x, -(z - center.y)) } else { libm::atan2(-(u - center.x), z - center.y) };
                        (phi - angle0) / (angle1 - angle0)
                    }
                };
                Vec2::new(longit, span_t)
            }
            RegionId::Thickness(_) => match surface {
                Surface::Plane(pl) => {
                    let n = unit(pl.normal);
                    let up = if n.cross(Vec3::new(0.0, 0.0, 1.0)) == Vec3::ZERO {
                        Vec3::new(0.0, 1.0, 0.0)
                    } else {
                        unit(Vec3::new(0.0, 0.0, 1.0) - n * n.z)
                    };
                    let rx = up.cross(n);
                    let d = p - pl.origin;
                    Vec2::new(d.dot(rx), d.dot(up))
                }
                Surface::Cylinder(c) => {
                    let a = unit(c.axis);
                    let ref_u = if a.cross(Vec3::new(1.0, 0.0, 0.0)) == Vec3::ZERO {
                        Vec3::new(0.0, 1.0, 0.0)
                    } else {
                        unit(Vec3::new(1.0, 0.0, 0.0) - a * a.x)
                    };
                    let ref_v = a.cross(ref_u);
                    let d = p - c.origin;
                    Vec2::new(c.radius * libm::atan2(d.dot(ref_v), d.dot(ref_u)), d.dot(a))
                }
                _ => to_2d(canon, p),
            },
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

    let _ = (is_face_side, flange);
    Ok(groups
        .into_iter()
        .enumerate()
        .map(|(k, loops)| {
            let id = if k == 0 {
                base_id
            } else {
                let new_id = TopoId::derive("path_flange.split_face").id(feature).id(base_id).index(k as u64).finish();
                new_aliases.push((new_id, orig_base_id));
                new_id
            };
            FaceSpec { id, surface, loops }
        })
        .collect())
}
