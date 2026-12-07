//! Multi-segment profile construction (including joggles) for [`PathFlange`].

use std::collections::BTreeSet;
use std::f64::consts::{FRAC_PI_2, PI};
use std::sync::Arc as StdArc;

use datum_brep::{Arc, Body, BrepError, Cone, Curve, CurveSpec, Cylinder, FaceSpec, Ix, Plane, Surface, TopoId, Torus, Vertex, build_with_curves};
use datum_math::{Vec2, Vec3};

use super::super::{FlangePath, path_direction, unit};
use super::{PathFlange, RimBase, RimSegKind, RimSegment};
use crate::Placed;
use crate::sketch::{nearly_parallel, within_rounding};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum ProfileSpan {
    Bend { center: Vec2, r_top: f64, r_bot: f64, angle0: f64, angle1: f64 },
    Flat { top: [Vec2; 2], bot: [Vec2; 2], angle: f64, len: f64 },
}

impl ProfileSpan {
    fn bend_pt(center: Vec2, r: f64, angle: f64, curving_up: bool) -> Vec2 {
        let (sa, ca) = libm::sincos(angle);
        if curving_up { Vec2::new(center.x + r * sa, center.y - r * ca) } else { Vec2::new(center.x - r * sa, center.y + r * ca) }
    }

    pub(crate) fn ends(self) -> ([Vec2; 2], [Vec2; 2]) {
        match self {
            Self::Bend { center, r_top, r_bot, angle0, angle1 } => {
                let up = angle1 > angle0;
                (
                    [Self::bend_pt(center, r_top, angle0, up), Self::bend_pt(center, r_top, angle1, up)],
                    [Self::bend_pt(center, r_bot, angle0, up), Self::bend_pt(center, r_bot, angle1, up)],
                )
            }
            Self::Flat { top, bot, .. } => (top, bot),
        }
    }
}

fn wrap_pi(mut a: f64) -> f64 {
    while a <= -PI {
        a += 2.0 * PI;
    }
    while a > PI {
        a -= 2.0 * PI;
    }
    a
}

pub(crate) fn build_profile_spans(uv: &[Vec2], radius: f64, thickness: f64) -> Result<(f64, Vec<ProfileSpan>), BrepError> {
    if uv.len() < 3 {
        return Err(BrepError::Sketch("a multi-segment profile needs at least two segments".into()));
    }
    if uv[0].y.abs() > 1e-6 {
        return Err(BrepError::Sketch("the flange profile must start on the sheet face".into()));
    }

    // Stepped / grooved profile: starts inside the sheet (`uv[0].x < 0`), with alternating
    // vertical steps (connected by tangent S-bends) and outward horizontal shelves.
    let segs: Vec<(f64, f64)> = uv.windows(2).map(|w| (w[1].x - w[0].x, w[1].y - w[0].y)).collect();
    let is_vert = |du: f64, dv: f64| du.abs() < 1e-6 && dv.abs() > 1e-6;
    let is_horiz_out = |du: f64, dv: f64| dv.abs() < 1e-6 && du > 1e-6;
    let all_ortho = uv[0].x < -1e-6 && segs.iter().all(|&(du, dv)| is_vert(du, dv) || is_horiz_out(du, dv));
    let any_vert = segs.iter().any(|&(du, dv)| is_vert(du, dv));
    let no_adj_vert = segs.windows(2).all(|w| !(is_vert(w[0].0, w[0].1) && is_vert(w[1].0, w[1].1)));
    if all_ortho && any_vert && no_adj_vert {
        let sum_r = 2.0 * radius + thickness;
        let step_geom = |d: f64| {
            if d < sum_r {
                let alpha = libm::acos((1.0 - d / sum_r).clamp(-1.0, 1.0));
                (alpha, sum_r * libm::sin(alpha), 0.0)
            } else {
                (FRAC_PI_2, sum_r, d - sum_r)
            }
        };
        let mut total_flat = 0.0;
        let mut total_w_bends = 0.0;
        for &(du, dv) in &segs {
            if is_vert(du, dv) {
                total_w_bends += step_geom(dv.abs()).1;
            } else {
                total_flat += du;
            }
        }
        let mut u_start = uv[uv.len() - 1].x - total_flat - total_w_bends;
        if u_start.abs() < 1e-9 {
            u_start = 0.0;
        }
        if u_start > 1e-6 {
            return Err(BrepError::Sketch("the joggle transitions extend past the sheet boundary".into()));
        }
        let mut cur_u = u_start;
        let mut cur_v = 0.0;
        let mut spans = Vec::with_capacity(segs.len() * 3);
        for &(du, dv) in &segs {
            if is_vert(du, dv) {
                let d = dv.abs();
                let sign = dv.signum();
                let (alpha, w_bends, h_web) = step_geom(d);
                let (r1_top, r1_bot, r2_top, r2_bot) = if sign > 0.0 {
                    (radius, radius + thickness, radius + thickness, radius)
                } else {
                    (radius + thickness, radius, radius, radius + thickness)
                };
                let c1 = Vec2::new(cur_u, cur_v + sign * r1_top);
                let c2 = Vec2::new(cur_u + w_bends, cur_v + dv - sign * r2_top);
                let b1 = ProfileSpan::Bend { center: c1, r_top: r1_top, r_bot: r1_bot, angle0: 0.0, angle1: sign * alpha };
                spans.push(b1);
                if h_web > 1e-7 {
                    let ([_, top1], [_, bot1]) = b1.ends();
                    let top_end = Vec2::new(top1.x, top1.y + sign * h_web);
                    let bot_end = Vec2::new(bot1.x, bot1.y + sign * h_web);
                    spans.push(ProfileSpan::Flat { top: [top1, top_end], bot: [bot1, bot_end], angle: sign * FRAC_PI_2, len: h_web });
                }
                spans.push(ProfileSpan::Bend { center: c2, r_top: r2_top, r_bot: r2_bot, angle0: sign * alpha, angle1: 0.0 });
                cur_u += w_bends;
                cur_v += dv;
            } else {
                spans.push(ProfileSpan::Flat {
                    top: [Vec2::new(cur_u, cur_v), Vec2::new(cur_u + du, cur_v)],
                    bot: [Vec2::new(cur_u, cur_v - thickness), Vec2::new(cur_u + du, cur_v - thickness)],
                    angle: 0.0,
                    len: du,
                });
                cur_u += du;
            }
        }
        return Ok((u_start, spans));
    }

    // General multi-segment polyline profile.
    let mut u_start = uv[0].x;
    if u_start.abs() < 1e-9 {
        u_start = 0.0;
    }
    if u_start > 1e-6 {
        return Err(BrepError::Sketch("the flange profile must start on or inside the sheet boundary".into()));
    }
    let m = uv.len() - 1;
    let mut dirs = Vec::with_capacity(m);
    let mut lens = Vec::with_capacity(m);
    let mut angles = Vec::with_capacity(m);
    for k in 0..m {
        let d = Vec2::new(uv[k + 1].x - uv[k].x, uv[k + 1].y - uv[k].y);
        let l = libm::hypot(d.x, d.y);
        if l <= 1e-9 {
            return Err(BrepError::Degenerate("zero-length segment in flange profile".into()));
        }
        dirs.push(Vec2::new(d.x / l, d.y / l));
        lens.push(l);
        angles.push(libm::atan2(d.y, d.x));
    }

    let mut turns = Vec::with_capacity(m);
    let mut setbacks = Vec::with_capacity(m);
    for k in 0..m {
        let prev = if k == 0 { 0.0 } else { angles[k - 1] };
        let dt = wrap_pi(angles[k] - prev);
        if (dt.abs() - PI).abs() < 1e-6 {
            return Err(BrepError::Degenerate("180-degree fold in flange profile is not supported".into()));
        }
        turns.push(dt);
        let r_top = if dt > 0.0 { radius } else { radius + thickness };
        setbacks.push(if k == 0 || dt.abs() < 1e-6 { 0.0 } else { r_top * libm::tan(0.5 * dt.abs()) });
    }

    let mut cur_top = Vec2::new(u_start, 0.0);
    let mut cur_bot = Vec2::new(u_start, -thickness);
    let mut spans = Vec::with_capacity(2 * m);
    for k in 0..m {
        let dt = turns[k];
        if dt.abs() >= 1e-6 {
            let prev = if k == 0 { 0.0 } else { angles[k - 1] };
            let up = dt > 0.0;
            let (r_top, r_bot) = if up { (radius, radius + thickness) } else { (radius + thickness, radius) };
            let (sp, cp) = libm::sincos(prev);
            let center = if up {
                Vec2::new(cur_top.x - r_top * sp, cur_top.y + r_top * cp)
            } else {
                Vec2::new(cur_top.x + r_top * sp, cur_top.y - r_top * cp)
            };
            let span = ProfileSpan::Bend { center, r_top, r_bot, angle0: prev, angle1: prev + dt };
            let ([_, t1], [_, b1]) = span.ends();
            spans.push(span);
            cur_top = t1;
            cur_bot = b1;
        }
        let trim_start = setbacks[k];
        let trim_end = if k + 1 < m { setbacks[k + 1] } else { 0.0 };
        let flat_len = lens[k] - trim_start - trim_end;
        if flat_len < -1e-7 {
            return Err(BrepError::Degenerate("bend radius is too large for a profile segment".into()));
        }
        if flat_len > 1e-7 {
            let next_top = Vec2::new(cur_top.x + dirs[k].x * flat_len, cur_top.y + dirs[k].y * flat_len);
            let next_bot = Vec2::new(cur_bot.x + dirs[k].x * flat_len, cur_bot.y + dirs[k].y * flat_len);
            spans.push(ProfileSpan::Flat { top: [cur_top, next_top], bot: [cur_bot, next_bot], angle: angles[k], len: flat_len });
            cur_top = next_top;
            cur_bot = next_bot;
        }
    }
    if spans.is_empty() {
        return Err(BrepError::Degenerate("flange profile produced no spans".into()));
    }
    Ok((u_start, spans))
}

struct MultiStation {
    base: Vec3,
    outward: Vec3,
    tangent: Vec3,
    chosen_vid: TopoId,
    other_vid: TopoId,
    top_ids: Vec<TopoId>,
    bot_ids: Vec<TopoId>,
}

fn arc_spec(from: TopoId, to: TopoId, center: Vec3, axis: Vec3, radius: f64) -> CurveSpec {
    CurveSpec { from, to, curve: Curve::Arc(Arc { center, axis, radius }) }
}

fn flat_surface_on_arc(turn_center: Vec3, turn_radius: f64, sense: f64, normal: Vec3, pt: Vec2, angle: f64, is_top: bool) -> Surface {
    let (mut s, mut c) = libm::sincos(angle);
    if s.abs() < 1e-9 {
        s = 0.0;
        c = c.signum();
    } else if c.abs() < 1e-9 {
        c = 0.0;
        s = s.signum();
    }
    let sign = if is_top { 1.0 } else { -1.0 };
    let origin = turn_center + normal * pt.y;
    if s == 0.0 {
        Surface::Plane(Plane { origin, normal: normal * (c.signum() * sign) })
    } else if c == 0.0 {
        Surface::Cylinder(Cylinder { origin, axis: normal, radius: turn_radius + sense * pt.x, convex: (sense * (-s) * sign) > 0.0 })
    } else {
        Surface::Cone(Cone { origin, axis: normal, radius: turn_radius + sense * pt.x, slope: sense * c / s, convex: (sense * (-s) * sign) > 0.0 })
    }
}

fn tip_surface_on_arc(turn_center: Vec3, turn_radius: f64, sense: f64, normal: Vec3, pt: Vec2, angle: f64) -> Surface {
    let (mut s, mut c) = libm::sincos(angle);
    if s.abs() < 1e-9 {
        s = 0.0;
        c = c.signum();
    } else if c.abs() < 1e-9 {
        c = 0.0;
        s = s.signum();
    }
    let origin = turn_center + normal * pt.y;
    if c == 0.0 {
        Surface::Plane(Plane { origin, normal: normal * s.signum() })
    } else if s == 0.0 {
        Surface::Cylinder(Cylinder { origin, axis: normal, radius: turn_radius + sense * pt.x, convex: (sense * c) > 0.0 })
    } else {
        Surface::Cone(Cone { origin, axis: normal, radius: turn_radius + sense * pt.x, slope: -sense * s / c, convex: (sense * c) > 0.0 })
    }
}

pub(crate) fn build_multi_span_flange(
    feature: TopoId,
    body: &Body,
    path: &FlangePath,
    profile: &Placed,
    points: &[Vec3],
    radius: f64,
    flip: bool,
) -> Result<PathFlange, BrepError> {
    if flip {
        return Err(BrepError::Unsupported("flip is not supported for multi-segment profile flanges".into()));
    }
    let face = body.faces().binary_search_by_key(&path.face, |f| f.id).map_err(|_| BrepError::LostReference("flange path face".into()))?;
    let normal = unit(body.faces()[face].surface.plane().ok_or_else(|| BrepError::Degenerate("flange path needs a planar sheet".into()))?.normal);

    let (attach_h, attach_end, _) = super::super::path_profile_attachment(body, path, points, profile.frame[3])
        .ok_or_else(|| BrepError::Sketch("the flange profile must start on the path and lie across it".into()))?;
    let half = |h: Ix| body.half_edges()[h as usize];
    let attach_v = half(if attach_end { body.next(attach_h) } else { attach_h }).origin;
    let attach_pt = body.point(attach_v);
    let attach_tangent = unit(path_direction(body, attach_h, attach_end));
    let attach_outward = attach_tangent.cross(normal);

    let uv: Vec<Vec2> = points.iter().map(|&p| Vec2::new((p - attach_pt).dot(attach_outward), (p - attach_pt).dot(normal))).collect();

    let face_of = |h| body.loops()[half(h).loop_ix as usize].face;
    let origin = |h| half(h).origin;
    let mut gone = BTreeSet::new();
    let mut across_sheet = BTreeSet::new();
    let mut pairs = Vec::with_capacity(path.half_edges.len() + 1);
    for &h in &path.half_edges {
        let wall = half(h).twin;
        let wall_face = face_of(wall);
        let across = body.next(wall);
        let opposite = body.next(across);
        let back = body.next(opposite);
        if body.next(back) != wall || !gone.insert(wall_face) {
            return Err(BrepError::Unsupported("each path edge needs a four-sided sheet wall".into()));
        }
        let opposite_face = &body.faces()[face_of(half(opposite).twin) as usize];
        if !opposite_face.surface.plane().is_some_and(|p| nearly_parallel(p.normal, normal) && p.normal.dot(normal) < 0.0) {
            return Err(BrepError::Unsupported("a path flange needs opposite planar sheet faces".into()));
        }
        across_sheet.insert(opposite_face.id);
        let start = [origin(h), origin(opposite)];
        if let Some(previous) = pairs.last() {
            if *previous != start {
                return Err(BrepError::Degenerate("the opposite sheet edges do not meet".into()));
            }
        } else {
            pairs.push(start);
        }
        pairs.push([origin(body.next(h)), origin(back)]);
    }
    if path.closed {
        if pairs.last() != pairs.first() {
            return Err(BrepError::Degenerate("the opposite sheet edges do not meet".into()));
        }
        pairs.pop();
    }
    let thickness = (body.point(pairs[0][0]) - body.point(pairs[0][1])).dot(normal);
    if thickness <= 0.0 || !radius.is_finite() || radius <= 0.0 {
        return Err(BrepError::Degenerate("the flange path needs positive thickness and radius".into()));
    }

    let (u_start, spans) = build_profile_spans(&uv, radius, thickness)?;
    let num_spans = spans.len();
    let span_pts: Vec<(Vec2, Vec2)> = std::iter::once((Vec2::new(u_start, 0.0), Vec2::new(u_start, -thickness)))
        .chain(spans.iter().map(|s| {
            let ([_, t1], [_, b1]) = s.ends();
            (t1, b1)
        }))
        .collect();

    let role = |tag, source, index| TopoId::derive(tag).id(feature).id(source).index(index).finish();
    let mut vertices = body.vertices().to_vec();
    let mut curves = body.curve_specs();
    let mut stations = Vec::with_capacity(pairs.len());

    for (i, [chosen, other]) in pairs.into_iter().enumerate() {
        let a = body.point(chosen);
        let b = body.point(other);
        let error = a - b - normal * thickness;
        let size = a.to_array().into_iter().chain(b.to_array()).map(f64::abs).fold(thickness, f64::max);
        if !within_rounding(error.dot(error).sqrt(), size) {
            return Err(BrepError::Unsupported("path flange needs constant thickness across its entire boundary".into()));
        }
        let before = if path.closed && i == 0 {
            Some((path.half_edges[path.half_edges.len() - 1], true))
        } else {
            i.checked_sub(1).map(|j| (path.half_edges[j], true))
        };
        let after = path.half_edges.get(i).map(|&h| (h, false));
        let (h, at_end) = before
            .into_iter()
            .chain(after)
            .find(|&(h, _)| body.edge_arc(&body.edges()[half(h).edge as usize]).is_some())
            .or(before)
            .or(after)
            .ok_or_else(|| BrepError::Degenerate("flange path has no direction".into()))?;
        let tangent = unit(path_direction(body, h, at_end));
        let outward = tangent.cross(normal);
        let chosen_vid = body.vertices()[chosen as usize].id;
        let other_vid = body.vertices()[other as usize].id;
        let mut top_ids = Vec::with_capacity(num_spans + 1);
        let mut bot_ids = Vec::with_capacity(num_spans + 1);
        for (k, &(pt_top, pt_bot)) in span_pts.iter().enumerate() {
            if k == 0 && u_start == 0.0 {
                top_ids.push(chosen_vid);
                bot_ids.push(other_vid);
            } else {
                let tid = role("path_flange.prof_top", chosen_vid, k as u64);
                let bid = role("path_flange.prof_bot", chosen_vid, k as u64);
                vertices.push(Vertex { id: tid, point: a + outward * pt_top.x + normal * pt_top.y });
                vertices.push(Vertex { id: bid, point: a + outward * pt_bot.x + normal * pt_bot.y });
                top_ids.push(tid);
                bot_ids.push(bid);
            }
        }
        for (k, span) in spans.iter().enumerate() {
            if let ProfileSpan::Bend { center, r_top, r_bot, angle0, angle1 } = *span {
                let c3 = a + outward * center.x + normal * center.y;
                let axis = if angle1 > angle0 { outward.cross(normal) } else { -outward.cross(normal) };
                curves.push(arc_spec(top_ids[k], top_ids[k + 1], c3, axis, r_top));
                curves.push(arc_spec(bot_ids[k], bot_ids[k + 1], c3, axis, r_bot));
            }
        }
        stations.push(MultiStation { base: a, outward, tangent, chosen_vid, other_vid, top_ids, bot_ids });
    }

    let mut faces: Vec<FaceSpec> = (0..body.faces().len() as Ix).filter(|f| !gone.contains(f)).map(|f| body.face_spec(f)).collect();

    let last_h = path.half_edges[path.half_edges.len() - 1];
    let corner_end = if !path.closed
        && u_start < 0.0
        && num_spans >= 3
        && matches!(spans[num_spans - 1], ProfileSpan::Flat { angle, top, .. } if angle.abs() < 1e-9 && top[1].x.abs() < 1e-9)
    {
        let adj_h = body.next(last_h);
        let adj_e = &body.edges()[half(adj_h).edge as usize];
        let p_adj0 = body.point(half(adj_h).origin);
        let p_adj1 = body.point(half(body.next(adj_h)).origin);
        let adj_dir = p_adj1 - p_adj0;
        let adj_len = adj_dir.dot(adj_dir).sqrt();
        let st_last = &stations[stations.len() - 1];
        let p_in = st_last.base + st_last.outward * u_start;
        let collinear = body.edge_arc(adj_e).is_none()
            && adj_len > 1e-9
            && within_rounding(adj_dir.cross(st_last.outward).dot(adj_dir.cross(st_last.outward)).sqrt(), adj_len);
        let along_t = if adj_len > 1e-9 { (p_in - p_adj0).dot(adj_dir) / (adj_len * adj_len) } else { -1.0 };
        if collinear && along_t > 1e-6 && along_t < 1.0 - 1e-6 {
            None
        } else {
            let u_shelf = span_pts[num_spans - 1].0.x;
            let w_bends = u_shelf - u_start;
            let last_edge = &body.edges()[half(last_h).edge as usize];
            let turn_opt = body.edge_arc(last_edge);
            let geom = if let Some(turn) = turn_opt {
                let r_a3 = turn.radius;
                let radial = unit(st_last.base - (turn.center + normal * (st_last.base - turn.center).dot(normal)));
                let sense = if st_last.outward.dot(radial) > 0.0 { 1.0 } else { -1.0 };
                let p8_on_face = turn.center + normal * (st_last.base - turn.center).dot(normal);
                if w_bends < 2.0 * r_a3 {
                    let beta = libm::asin(w_bends / (2.0 * r_a3));
                    let (sb, cb) = libm::sincos(beta);
                    let e_chord = unit(st_last.tangent * cb + st_last.outward * (sense * sb));
                    let e_rad = unit(st_last.outward * cb - st_last.tangent * (sense * sb));
                    let q_rim = st_last.base - e_chord * w_bends;
                    let r_shelf = r_a3 + sense * u_shelf;
                    let a_vec = (q_rim - p8_on_face) - e_chord * radius;
                    let proj = a_vec.dot(e_rad);
                    let perp = a_vec.dot(e_chord);
                    let target_r = r_shelf + sense * radius;
                    let disc = target_r * target_r - perp * perp;
                    if disc > 0.0 {
                        let s_c = proj - disc.sqrt();
                        if s_c > 1e-4 {
                            let c_corner = q_rim - e_chord * radius - e_rad * s_c;
                            let dir_t = unit(c_corner - p8_on_face);
                            let out_t = dir_t * sense;
                            let base_t = p8_on_face + dir_t * r_a3;
                            Some((e_chord, e_rad, q_rim, c_corner, base_t, out_t, s_c))
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                let e_chord = st_last.tangent;
                let e_rad = st_last.outward;
                let q_rim = st_last.base - e_chord * w_bends;
                let s_c = -u_shelf - radius;
                if s_c > 1e-4 {
                    let c_corner = q_rim - e_chord * radius - e_rad * s_c;
                    let base_t = st_last.base - e_chord * (w_bends + radius);
                    Some((e_chord, e_rad, q_rim, c_corner, base_t, st_last.outward, s_c))
                } else {
                    None
                }
            };
            geom.map(|(e_chord, e_rad, q_rim, c_corner, base_t, out_t, s_c)| {
                let out_l = -e_chord;
                let base_l = q_rim - e_rad * s_c - out_l * u_shelf;
                let base_e = st_last.base - out_l * u_start;
                let make_corner_ids =
                    |sub: u64| {
                        let top: Vec<TopoId> = (0..num_spans)
                            .map(|k| {
                                if sub == 2 && k == 0 {
                                    st_last.chosen_vid
                                } else {
                                    role("path_flange.ctop", st_last.chosen_vid, sub * 100 + k as u64)
                                }
                            })
                            .collect();
                        let bot: Vec<TopoId> = (0..num_spans)
                            .map(|k| {
                                if sub == 2 && k == 0 {
                                    st_last.other_vid
                                } else {
                                    role("path_flange.cbot", st_last.chosen_vid, sub * 100 + k as u64)
                                }
                            })
                            .collect();
                        (top, bot)
                    };
                let (t_top, t_bot) = make_corner_ids(0);
                let (l_top, l_bot) = make_corner_ids(1);
                let (e_top, e_bot) = make_corner_ids(2);
                for (sub_base, sub_out, top_ids, bot_ids) in
                    [(base_t, out_t, &t_top, &t_bot), (base_l, out_l, &l_top, &l_bot), (base_e, out_l, &e_top, &e_bot)]
                {
                    for k in 0..num_spans {
                        let (pt_top, pt_bot) = span_pts[k];
                        if !(sub_base == base_e && k == 0) {
                            vertices.push(Vertex { id: top_ids[k], point: sub_base + sub_out * pt_top.x + normal * pt_top.y });
                            vertices.push(Vertex { id: bot_ids[k], point: sub_base + sub_out * pt_bot.x + normal * pt_bot.y });
                        }
                    }
                    for (k, span) in spans[..num_spans - 1].iter().enumerate() {
                        if let ProfileSpan::Bend { center, r_top, r_bot, angle0, angle1 } = *span {
                            let c3 = sub_base + sub_out * center.x + normal * center.y;
                            let axis = if angle1 > angle0 { sub_out.cross(normal) } else { -sub_out.cross(normal) };
                            curves.push(arc_spec(top_ids[k], top_ids[k + 1], c3, axis, r_top));
                            curves.push(arc_spec(bot_ids[k], bot_ids[k + 1], c3, axis, r_bot));
                        }
                    }
                }
                (e_rad, out_l, c_corner, base_l, t_top, t_bot, l_top, l_bot, e_top, e_bot, u_shelf)
            })
        }
    } else {
        None
    };

    for i in 0..path.half_edges.len() {
        let a = &stations[i];
        let b = &stations[(i + 1) % stations.len()];
        let h = path.half_edges[i];
        let edge = &body.edges()[half(h).edge as usize];
        let tangent = unit(path_direction(body, h, false));
        let turn_opt = body.edge_arc(edge);
        if i + 1 == path.half_edges.len()
            && let Some((e_rad, out_l, c_corner, base_l, ref t_top, ref t_bot, ref l_top, ref l_bot, ref e_top, ref e_bot, u_shelf)) = corner_end
        {
            let base_z = turn_opt.map_or(0.0, |turn| (a.base - turn.center).dot(normal));
            let sense = turn_opt.map_or(1.0, |turn| {
                let radial = unit(body.point(origin(h)) - turn.center);
                if a.outward.dot(radial) > 0.0 { 1.0 } else { -1.0 }
            });
            // 1. Shortened path edge from `a` to `T` (spans 0..S-1) + tip arc `a -> E`.
            if let Some(turn) = turn_opt {
                let axis = if h == edge.half { turn.axis } else { -turn.axis };
                let at_u = |u| turn.radius + sense * u;
                for k in 0..num_spans {
                    let (pt_top, pt_bot) = span_pts[k];
                    curves.push(arc_spec(a.top_ids[k], t_top[k], turn.center + normal * (base_z + pt_top.y), axis, at_u(pt_top.x)));
                    curves.push(arc_spec(a.bot_ids[k], t_bot[k], turn.center + normal * (base_z + pt_bot.y), axis, at_u(pt_bot.x)));
                }
                let (pt_top, pt_bot) = span_pts[num_spans];
                curves.push(arc_spec(a.top_ids[num_spans], e_top[num_spans - 1], turn.center + normal * (base_z + pt_top.y), axis, at_u(pt_top.x)));
                curves.push(arc_spec(a.bot_ids[num_spans], e_bot[num_spans - 1], turn.center + normal * (base_z + pt_bot.y), axis, at_u(pt_bot.x)));
            }
            for k in 0..num_spans {
                let (pt_top, pt_bot) = span_pts[k];
                let r_t = radius + (u_shelf - pt_top.x);
                let r_b = radius + (u_shelf - pt_bot.x);
                curves.push(arc_spec(t_top[k], l_top[k], c_corner + normal * pt_top.y, -normal, r_t));
                curves.push(arc_spec(t_bot[k], l_bot[k], c_corner + normal * pt_bot.y, -normal, r_b));
            }
            for (k, span) in spans[..num_spans - 1].iter().enumerate() {
                let (top_a, bot_a) = match *span {
                    ProfileSpan::Bend { center, r_top, r_bot, angle0, angle1 } => {
                        let up = angle1 > angle0;
                        if let Some(turn) = turn_opt {
                            let major = turn.radius + sense * center.x;
                            let t_center = turn.center + normal * (base_z + center.y);
                            (
                                Surface::Torus(Torus { center: t_center, axis: normal, major, minor: r_top, convex: !up }),
                                Surface::Torus(Torus { center: t_center, axis: normal, major, minor: r_bot, convex: up }),
                            )
                        } else {
                            let c3 = a.base + a.outward * center.x + normal * center.y;
                            (
                                Surface::Cylinder(Cylinder { origin: c3, axis: tangent, radius: r_top, convex: !up }),
                                Surface::Cylinder(Cylinder { origin: c3, axis: tangent, radius: r_bot, convex: up }),
                            )
                        }
                    }
                    ProfileSpan::Flat { top, angle, .. } => {
                        let (sa, ca) = libm::sincos(angle);
                        if let Some(turn) = turn_opt {
                            (
                                flat_surface_on_arc(turn.center + normal * base_z, turn.radius, sense, normal, top[0], angle, true),
                                flat_surface_on_arc(turn.center + normal * base_z, turn.radius, sense, normal, span.ends().1[0], angle, false),
                            )
                        } else {
                            let n_top = -a.outward * sa + normal * ca;
                            (
                                Surface::Plane(Plane { origin: a.base + a.outward * top[0].x + normal * top[0].y, normal: n_top }),
                                Surface::Plane(Plane {
                                    origin: a.base + a.outward * span.ends().1[0].x + normal * span.ends().1[0].y,
                                    normal: -n_top,
                                }),
                            )
                        }
                    }
                };
                faces.push(FaceSpec {
                    id: role("path_flange.face", edge.id, (k as u64) * 2),
                    surface: top_a,
                    loops: vec![vec![a.top_ids[k], a.top_ids[k + 1], t_top[k + 1], t_top[k]]],
                });
                faces.push(FaceSpec {
                    id: role("path_flange.face", edge.id, (k as u64) * 2 + 1),
                    surface: bot_a,
                    loops: vec![vec![a.bot_ids[k + 1], a.bot_ids[k], t_bot[k], t_bot[k + 1]]],
                });

                // 2. Corner fillet `T -> L`.
                let (top_c, bot_c) = match *span {
                    ProfileSpan::Bend { center, r_top, r_bot, angle0, angle1 } => {
                        let up = angle1 > angle0;
                        let major = radius + (u_shelf - center.x);
                        let t_center = c_corner + normal * center.y;
                        (
                            Surface::Torus(Torus { center: t_center, axis: normal, major, minor: r_top, convex: !up }),
                            Surface::Torus(Torus { center: t_center, axis: normal, major, minor: r_bot, convex: up }),
                        )
                    }
                    ProfileSpan::Flat { top, angle, .. } => (
                        flat_surface_on_arc(c_corner, radius + u_shelf, -1.0, normal, top[0], angle, true),
                        flat_surface_on_arc(c_corner, radius + u_shelf, -1.0, normal, span.ends().1[0], angle, false),
                    ),
                };
                faces.push(FaceSpec {
                    id: role("path_flange.corner_face", edge.id, (k as u64) * 2),
                    surface: top_c,
                    loops: vec![vec![t_top[k], t_top[k + 1], l_top[k + 1], l_top[k]]],
                });
                faces.push(FaceSpec {
                    id: role("path_flange.corner_face", edge.id, (k as u64) * 2 + 1),
                    surface: bot_c,
                    loops: vec![vec![t_bot[k + 1], t_bot[k], l_bot[k], l_bot[k + 1]]],
                });

                // 3. Straight radial S-transition `L -> E`.
                let (top_e, bot_e) = match *span {
                    ProfileSpan::Bend { center, r_top, r_bot, angle0, angle1 } => {
                        let up = angle1 > angle0;
                        let c3 = base_l + out_l * center.x + normal * center.y;
                        (
                            Surface::Cylinder(Cylinder { origin: c3, axis: e_rad, radius: r_top, convex: !up }),
                            Surface::Cylinder(Cylinder { origin: c3, axis: e_rad, radius: r_bot, convex: up }),
                        )
                    }
                    ProfileSpan::Flat { top, angle, .. } => {
                        let (sa, ca) = libm::sincos(angle);
                        let n_top = -out_l * sa + normal * ca;
                        (
                            Surface::Plane(Plane { origin: base_l + out_l * top[0].x + normal * top[0].y, normal: n_top }),
                            Surface::Plane(Plane { origin: base_l + out_l * span.ends().1[0].x + normal * span.ends().1[0].y, normal: -n_top }),
                        )
                    }
                };
                faces.push(FaceSpec {
                    id: role("path_flange.end_face", edge.id, (k as u64) * 2),
                    surface: top_e,
                    loops: vec![vec![l_top[k], l_top[k + 1], e_top[k + 1], e_top[k]]],
                });
                faces.push(FaceSpec {
                    id: role("path_flange.end_face", edge.id, (k as u64) * 2 + 1),
                    surface: bot_e,
                    loops: vec![vec![l_bot[k + 1], l_bot[k], e_bot[k], e_bot[k + 1]]],
                });
            }

            // 4. Clean shelf face (S - 1) & tip face.
            let shelf_k = num_spans - 1;
            let (pt_top_s, pt_bot_s) = span_pts[shelf_k];
            faces.push(FaceSpec {
                id: role("path_flange.face", edge.id, (shelf_k as u64) * 2),
                surface: Surface::Plane(Plane { origin: a.base + normal * pt_top_s.y, normal }),
                loops: vec![vec![a.top_ids[shelf_k], a.top_ids[num_spans], e_top[shelf_k], l_top[shelf_k], t_top[shelf_k]]],
            });
            faces.push(FaceSpec {
                id: role("path_flange.face", edge.id, (shelf_k as u64) * 2 + 1),
                surface: Surface::Plane(Plane { origin: a.base + normal * pt_bot_s.y, normal: -normal }),
                loops: vec![vec![a.bot_ids[num_spans], a.bot_ids[shelf_k], t_bot[shelf_k], l_bot[shelf_k], e_bot[shelf_k]]],
            });
            let tip_surf = if let Some(turn) = turn_opt {
                tip_surface_on_arc(turn.center + normal * base_z, turn.radius, sense, normal, span_pts[num_spans].0, 0.0)
            } else {
                Surface::Plane(Plane { origin: a.base + a.outward * span_pts[num_spans].0.x + normal * span_pts[num_spans].0.y, normal: a.outward })
            };
            faces.push(FaceSpec {
                id: role("path_flange.tip", edge.id, 0),
                surface: tip_surf,
                loops: vec![vec![a.top_ids[num_spans], a.bot_ids[num_spans], e_bot[shelf_k], e_top[shelf_k]]],
            });
            continue;
        }
        if let Some(turn) = turn_opt {
            let axis = if h == edge.half { turn.axis } else { -turn.axis };
            let radial = unit(body.point(origin(h)) - turn.center);
            let sense = if a.outward.dot(radial) > 0.0 { 1.0 } else { -1.0 };
            let at_u = |u| turn.radius + sense * u;
            let k_start = usize::from(u_start == 0.0);
            for (k, &(pt_top, pt_bot)) in span_pts.iter().enumerate().skip(k_start) {
                let r_t = at_u(pt_top.x);
                let r_b = at_u(pt_bot.x);
                if r_t <= 0.0 || r_b <= 0.0 {
                    return Err(BrepError::Degenerate("path flange crosses the axis of a turn".into()));
                }
                let base_z = (a.base - turn.center).dot(normal);
                curves.push(arc_spec(a.top_ids[k], b.top_ids[k], turn.center + normal * (base_z + pt_top.y), axis, r_t));
                curves.push(arc_spec(a.bot_ids[k], b.bot_ids[k], turn.center + normal * (base_z + pt_bot.y), axis, r_b));
            }
        }
        let base_z = turn_opt.map_or(0.0, |turn| (a.base - turn.center).dot(normal));
        let sense = turn_opt.map_or(1.0, |turn| {
            let radial = unit(body.point(origin(h)) - turn.center);
            if a.outward.dot(radial) > 0.0 { 1.0 } else { -1.0 }
        });

        for (k, span) in spans.iter().enumerate() {
            let (top_surf, bot_surf) = match *span {
                ProfileSpan::Bend { center, r_top, r_bot, angle0, angle1 } => {
                    let c3 = a.base + a.outward * center.x + normal * center.y;
                    let up = angle1 > angle0;
                    if let Some(turn) = turn_opt {
                        let major = turn.radius + sense * center.x;
                        if major <= 0.0 {
                            return Err(BrepError::Degenerate("path flange crosses the axis of a turn".into()));
                        }
                        let t_center = turn.center + normal * (base_z + center.y);
                        (
                            Surface::Torus(Torus { center: t_center, axis: normal, major, minor: r_top, convex: !up }),
                            Surface::Torus(Torus { center: t_center, axis: normal, major, minor: r_bot, convex: up }),
                        )
                    } else {
                        (
                            Surface::Cylinder(Cylinder { origin: c3, axis: tangent, radius: r_top, convex: !up }),
                            Surface::Cylinder(Cylinder { origin: c3, axis: tangent, radius: r_bot, convex: up }),
                        )
                    }
                }
                ProfileSpan::Flat { top, angle, .. } => {
                    let (sa, ca) = libm::sincos(angle);
                    if let Some(turn) = turn_opt {
                        (
                            flat_surface_on_arc(turn.center + normal * base_z, turn.radius, sense, normal, top[0], angle, true),
                            flat_surface_on_arc(turn.center + normal * base_z, turn.radius, sense, normal, span.ends().1[0], angle, false),
                        )
                    } else {
                        let n_top = -a.outward * sa + normal * ca;
                        let pt_top = a.base + a.outward * top[0].x + normal * top[0].y;
                        let pt_bot = a.base + a.outward * span.ends().1[0].x + normal * span.ends().1[0].y;
                        (Surface::Plane(Plane { origin: pt_top, normal: n_top }), Surface::Plane(Plane { origin: pt_bot, normal: -n_top }))
                    }
                }
            };
            faces.push(FaceSpec {
                id: role("path_flange.face", edge.id, (k as u64) * 2),
                surface: top_surf,
                loops: vec![vec![a.top_ids[k], a.top_ids[k + 1], b.top_ids[k + 1], b.top_ids[k]]],
            });
            faces.push(FaceSpec {
                id: role("path_flange.face", edge.id, (k as u64) * 2 + 1),
                surface: bot_surf,
                loops: vec![vec![a.bot_ids[k + 1], a.bot_ids[k], b.bot_ids[k], b.bot_ids[k + 1]]],
            });
        }

        let last_angle = match spans[num_spans - 1] {
            ProfileSpan::Bend { angle1, .. } => angle1,
            ProfileSpan::Flat { angle, .. } => angle,
        };
        let (sa, ca) = libm::sincos(last_angle);
        let tip_surf = if let Some(turn) = turn_opt {
            tip_surface_on_arc(turn.center + normal * base_z, turn.radius, sense, normal, span_pts[num_spans].0, last_angle)
        } else {
            let pt = a.base + a.outward * span_pts[num_spans].0.x + normal * span_pts[num_spans].0.y;
            Surface::Plane(Plane { origin: pt, normal: a.outward * ca + normal * sa })
        };
        faces.push(FaceSpec {
            id: role("path_flange.tip", edge.id, 0),
            surface: tip_surf,
            loops: vec![vec![a.top_ids[num_spans], a.bot_ids[num_spans], b.bot_ids[num_spans], b.top_ids[num_spans]]],
        });
    }

    let opp_id = *across_sheet.first().ok_or_else(|| BrepError::Unsupported("a path flange needs an opposite sheet face".into()))?;
    if u_start == 0.0 {
        if !path.closed {
            for (station, end) in [(&stations[0], false), (&stations[stations.len() - 1], true)] {
                let mut ids: Vec<TopoId> = station.top_ids.iter().copied().chain(station.bot_ids.iter().copied().rev()).collect();
                if !end {
                    ids.reverse();
                }
                faces.push(FaceSpec {
                    id: role("path_flange.cap", station.chosen_vid, u64::from(end)),
                    surface: Surface::Plane(Plane { origin: station.base, normal: if end { station.tangent } else { -station.tangent } }),
                    loops: vec![ids],
                });
            }
        }
    } else if path.closed {
        let mut replace_loop = |fid: TopoId, pairs_old_new: &[(TopoId, TopoId)]| {
            if let Some(f) = faces.iter_mut().find(|f| f.id == fid) {
                for lp in &mut f.loops {
                    for vid in lp.iter_mut() {
                        if let Some(&(_, new_id)) = pairs_old_new.iter().find(|&&(old, _)| old == *vid) {
                            *vid = new_id;
                        }
                    }
                }
            }
        };
        let top_map: Vec<(TopoId, TopoId)> = stations.iter().map(|s| (s.chosen_vid, s.top_ids[0])).collect();
        let bot_map: Vec<(TopoId, TopoId)> = stations.iter().map(|s| (s.other_vid, s.bot_ids[0])).collect();
        replace_loop(path.face, &top_map);
        replace_loop(opp_id, &bot_map);
    } else {
        // Open path with inward step (`u_start < 0.0`): replace path vertices on top/bottom sheet faces,
        // shortening collinear end edges or splitting non-collinear ends like a stamped die.
        let mut top_insert_after: Vec<(TopoId, TopoId)> = Vec::new();
        let mut top_insert_before: Vec<(TopoId, TopoId)> = Vec::new();
        let mut bot_insert_after: Vec<(TopoId, TopoId)> = Vec::new();
        let mut bot_insert_before: Vec<(TopoId, TopoId)> = Vec::new();
        let replace_vert_in_all = |old_v: TopoId, new_v: TopoId, faces: &mut [FaceSpec]| {
            for f in faces.iter_mut() {
                for lp in &mut f.loops {
                    for vid in lp.iter_mut() {
                        if *vid == old_v {
                            *vid = new_v;
                        }
                    }
                }
            }
        };

        let first_h = path.half_edges[0];
        let last_h = path.half_edges[path.half_edges.len() - 1];
        let first_loop = body.loops()[half(first_h).loop_ix as usize];
        let prev_first = if first_h == first_loop.first { first_loop.first + first_loop.len - 1 } else { first_h - 1 };
        let end_specs = [(0usize, false, prev_first), (stations.len() - 1, true, body.next(last_h))];
        let mut replaced_path_top: Vec<(TopoId, TopoId)> = stations.iter().map(|s| (s.chosen_vid, s.top_ids[0])).collect();
        let mut replaced_path_bot: Vec<(TopoId, TopoId)> = stations.iter().map(|s| (s.other_vid, s.bot_ids[0])).collect();

        for (st_ix, end, adj_h) in end_specs {
            let st_chosen = stations[st_ix].chosen_vid;
            let st_other = stations[st_ix].other_vid;
            let st_top0 = stations[st_ix].top_ids[0];
            let st_bot0 = stations[st_ix].bot_ids[0];
            let st_base = stations[st_ix].base;
            let st_outward = stations[st_ix].outward;
            let st_tangent = stations[st_ix].tangent;
            let adj_e = &body.edges()[half(adj_h).edge as usize];
            let p_adj0 = body.point(half(adj_h).origin);
            let p_adj1 = body.point(half(body.next(adj_h)).origin);
            let adj_dir = p_adj1 - p_adj0;
            let adj_len = adj_dir.dot(adj_dir).sqrt();
            let p_in = st_base + st_outward * u_start;
            let collinear = body.edge_arc(adj_e).is_none()
                && adj_len > 1e-9
                && within_rounding(adj_dir.cross(st_outward).dot(adj_dir.cross(st_outward)).sqrt(), adj_len);
            let along_t = if adj_len > 1e-9 { (p_in - p_adj0).dot(adj_dir) / (adj_len * adj_len) } else { -1.0 };

            if collinear && along_t > 1e-6 && along_t < 1.0 - 1e-6 {
                // Case B: collinear straight adjacent edge — shorten it.
                let mut ids: Vec<TopoId> = stations[st_ix].top_ids.iter().copied().chain(stations[st_ix].bot_ids.iter().copied().rev()).collect();
                if !end {
                    ids.reverse();
                }
                faces.push(FaceSpec {
                    id: role("path_flange.cap", st_chosen, u64::from(end)),
                    surface: Surface::Plane(Plane { origin: st_base, normal: if end { st_tangent } else { -st_tangent } }),
                    loops: vec![ids],
                });
                let adj_wall_fid = body.faces()[face_of(half(adj_h).twin) as usize].id;
                if let Some(wf) = faces.iter_mut().find(|f| f.id == adj_wall_fid) {
                    replace_vert_in_all(st_chosen, st_top0, std::slice::from_mut(wf));
                    replace_vert_in_all(st_other, st_bot0, std::slice::from_mut(wf));
                }
            } else if end && let Some((e_rad, _, _, _, ref t_top, ref t_bot, ref l_top, ref l_bot, ref e_top, ref e_bot, _)) = corner_end {
                replaced_path_top.retain(|&(o, _)| o != st_chosen);
                replaced_path_bot.retain(|&(o, _)| o != st_other);
                top_insert_before.push((st_chosen, t_top[0]));
                top_insert_before.push((st_chosen, l_top[0]));
                bot_insert_after.push((st_other, l_bot[0]));
                bot_insert_after.push((st_other, t_bot[0]));
                let ids: Vec<TopoId> = e_top.iter().copied().chain(e_bot.iter().copied().rev()).collect();
                faces.push(FaceSpec {
                    id: role("path_flange.cap", st_chosen, u64::from(end)),
                    surface: Surface::Plane(Plane { origin: st_base, normal: e_rad }),
                    loops: vec![ids],
                });
            } else {
                // Case C: non-collinear adjacent edge — stamped-die split.
                replaced_path_top.retain(|&(o, _)| o != st_chosen);
                replaced_path_bot.retain(|&(o, _)| o != st_other);
                let down = match spans[0] {
                    ProfileSpan::Bend { angle0, angle1, .. } => angle1 < angle0,
                    ProfileSpan::Flat { .. } => false,
                };
                let target_v = if down { -thickness } else { 0.0 };
                let (q_span_ix, q_uv) = find_v_crossing(&spans, down, target_v).ok_or_else(|| {
                    BrepError::Unsupported("inward joggle at a non-collinear end requires step depth greater than sheet thickness".into())
                })?;

                let q_pt3 = st_base + st_outward * q_uv.x + normal * q_uv.y;
                let (span_t0, span_t1) = if down {
                    (stations[st_ix].top_ids[q_span_ix], stations[st_ix].top_ids[q_span_ix + 1])
                } else {
                    (stations[st_ix].bot_ids[q_span_ix], stations[st_ix].bot_ids[q_span_ix + 1])
                };
                let near = |a: Vec2, b: Vec2| libm::hypot(a.x - b.x, a.y - b.y) < 1e-7;
                let q_id = if down && near(q_uv, span_pts[q_span_ix].0) {
                    span_t0
                } else if down && near(q_uv, span_pts[q_span_ix + 1].0) {
                    span_t1
                } else if !down && near(q_uv, span_pts[q_span_ix].1) {
                    span_t0
                } else if !down && near(q_uv, span_pts[q_span_ix + 1].1) {
                    span_t1
                } else {
                    let qid = role("path_flange.die_split", st_chosen, u64::from(end));
                    vertices.push(Vertex { id: qid, point: q_pt3 });
                    // Split the station arc if this span is a Bend.
                    if let ProfileSpan::Bend { center, r_top, r_bot, angle0, angle1 } = spans[q_span_ix] {
                        let r = if down { r_top } else { r_bot };
                        let c3 = st_base + st_outward * center.x + normal * center.y;
                        let axis = if angle1 > angle0 { st_outward.cross(normal) } else { -st_outward.cross(normal) };
                        curves.retain(|cs| !((cs.from == span_t0 && cs.to == span_t1) || (cs.from == span_t1 && cs.to == span_t0)));
                        curves.push(arc_spec(span_t0, qid, c3, axis, r));
                        curves.push(arc_spec(qid, span_t1, c3, axis, r));
                    }
                    // Insert `qid` into the adjacent span face loop on `end_edge`.
                    let adj_path_edge = if end { body.edges()[half(last_h).edge as usize].id } else { body.edges()[half(first_h).edge as usize].id };
                    let span_face_id = role("path_flange.face", adj_path_edge, (q_span_ix as u64) * 2 + u64::from(!down));
                    if let Some(sf) = faces.iter_mut().find(|f| f.id == span_face_id) {
                        for lp in &mut sf.loops {
                            insert_between(lp, span_t0, span_t1, qid);
                        }
                    }
                    qid
                };

                let cap_normal = if end { st_tangent } else { -st_tangent };
                if down {
                    if end {
                        top_insert_before.push((st_chosen, st_top0));
                        if q_id != st_bot0 {
                            bot_insert_after.push((st_other, q_id));
                            bot_insert_after.push((st_other, st_bot0));
                        } else {
                            bot_insert_after.push((st_other, st_bot0));
                        }
                    } else {
                        top_insert_after.push((st_chosen, st_top0));
                        bot_insert_before.push((st_other, st_bot0));
                        if q_id != st_bot0 {
                            bot_insert_before.push((st_other, q_id));
                        }
                    }
                    let mut f1 = vec![st_chosen];
                    f1.extend_from_slice(&stations[st_ix].top_ids[..=q_span_ix]);
                    if f1.last().copied() != Some(q_id) {
                        f1.push(q_id);
                    }
                    f1.push(st_other);

                    let mut f2 = vec![st_bot0];
                    if q_id != st_bot0 {
                        f2.push(q_id);
                    }
                    f2.extend(stations[st_ix].top_ids[q_span_ix + 1..].iter().copied().filter(|&id| id != q_id));
                    f2.extend(stations[st_ix].bot_ids[1..].iter().copied().rev());

                    if !end {
                        f1.reverse();
                        f2.reverse();
                    }
                    faces.push(FaceSpec {
                        id: role("path_flange.cap_panel", st_chosen, u64::from(end)),
                        surface: Surface::Plane(Plane { origin: st_base, normal: -cap_normal }),
                        loops: vec![f1],
                    });
                    faces.push(FaceSpec {
                        id: role("path_flange.cap_joggle", st_chosen, u64::from(end)),
                        surface: Surface::Plane(Plane { origin: st_base, normal: cap_normal }),
                        loops: vec![f2],
                    });
                } else {
                    if end {
                        bot_insert_after.push((st_other, st_bot0));
                        top_insert_before.push((st_chosen, st_top0));
                        if q_id != st_top0 {
                            top_insert_before.push((st_chosen, q_id));
                        }
                    } else {
                        bot_insert_before.push((st_other, st_bot0));
                        if q_id != st_top0 {
                            top_insert_after.push((st_chosen, q_id));
                            top_insert_after.push((st_chosen, st_top0));
                        } else {
                            top_insert_after.push((st_chosen, st_top0));
                        }
                    }
                    let mut f1 = vec![st_other];
                    f1.extend_from_slice(&stations[st_ix].bot_ids[..=q_span_ix]);
                    if f1.last().copied() != Some(q_id) {
                        f1.push(q_id);
                    }
                    f1.push(st_chosen);

                    let mut f2 = vec![st_top0];
                    if q_id != st_top0 {
                        f2.push(q_id);
                    }
                    f2.extend(stations[st_ix].bot_ids[q_span_ix + 1..].iter().copied().filter(|&id| id != q_id));
                    f2.extend(stations[st_ix].top_ids[1..].iter().copied().rev());

                    if end {
                        f1.reverse();
                        f2.reverse();
                    }
                    faces.push(FaceSpec {
                        id: role("path_flange.cap_panel", st_chosen, u64::from(end)),
                        surface: Surface::Plane(Plane { origin: st_base, normal: -cap_normal }),
                        loops: vec![f1],
                    });
                    faces.push(FaceSpec {
                        id: role("path_flange.cap_joggle", st_chosen, u64::from(end)),
                        surface: Surface::Plane(Plane { origin: st_base, normal: cap_normal }),
                        loops: vec![f2],
                    });
                }
            }
        }

        let mut update_sheet_face = |fid: TopoId, repls: &[(TopoId, TopoId)], ins_after: &[(TopoId, TopoId)], ins_before: &[(TopoId, TopoId)]| {
            if let Some(f) = faces.iter_mut().find(|f| f.id == fid) {
                for lp in &mut f.loops {
                    let mut next = Vec::with_capacity(lp.len() + 2);
                    for &v in lp.iter() {
                        for &(_, extra) in ins_before.iter().filter(|&&(k, _)| k == v) {
                            next.push(extra);
                        }
                        let mapped = repls.iter().find(|&&(o, _)| o == v).map_or(v, |&(_, n)| n);
                        next.push(mapped);
                        for &(_, extra) in ins_after.iter().filter(|&&(k, _)| k == v) {
                            next.push(extra);
                        }
                    }
                    *lp = next;
                }
            }
        };
        update_sheet_face(path.face, &replaced_path_top, &top_insert_after, &top_insert_before);
        update_sheet_face(opp_id, &replaced_path_bot, &bot_insert_after, &bot_insert_before);
    }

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
    curves.retain(|c| active_edges.contains(&(c.from.min(c.to), c.from.max(c.to))));
    let used_verts: BTreeSet<TopoId> = faces.iter().flat_map(|f| f.loops.iter().flatten().copied()).collect();
    vertices.retain(|v| used_verts.contains(&v.id));

    let built = build_with_curves(vertices, faces, curves)?;
    let edges = path.half_edges.iter().map(|&h| body.edges()[half(h).edge as usize].id).collect();
    Ok(PathFlange {
        base: StdArc::new(if u_start < 0.0 { body.clone() } else { built.clone() }),
        body: built,
        feature,
        face: path.face,
        opposite: (across_sheet.len() == 1).then(|| across_sheet.first().copied()).flatten(),
        path: edges,
        radius,
        thickness,
        height: 0.0,
        angle: FRAC_PI_2,
        closed: path.closed,
        inner_is_selected: true,
        straight: Vec::new(),
        cuts: Vec::new(),
        face_aliases: Vec::new(),
        profile_spans: spans,
        u_start,
        rim_base: None,
    })
}

fn find_v_crossing(spans: &[ProfileSpan], use_top: bool, target_v: f64) -> Option<(usize, Vec2)> {
    for (ix, &span) in spans.iter().enumerate() {
        let ([t0, t1], [b0, b1]) = span.ends();
        let (p0, p1) = if use_top { (t0, t1) } else { (b0, b1) };
        let d0 = p0.y - target_v;
        let d1 = p1.y - target_v;
        if d0.abs() < 1e-7 {
            return Some((ix, p0));
        }
        if d1.abs() < 1e-7 {
            return Some((ix, p1));
        }
        if (d0 > 0.0) != (d1 > 0.0) {
            let pt = match span {
                ProfileSpan::Flat { .. } => {
                    let t = (target_v - p0.y) / (p1.y - p0.y);
                    Vec2::new(p0.x + (p1.x - p0.x) * t, target_v)
                }
                ProfileSpan::Bend { center, r_top, r_bot, angle0, angle1 } => {
                    let r = if use_top { r_top } else { r_bot };
                    let up = angle1 > angle0;
                    let cos_a = if up { (center.y - target_v) / r } else { (target_v - center.y) / r };
                    let a_abs = libm::acos(cos_a.clamp(-1.0, 1.0));
                    let a = if angle1 < 0.0 || angle0 < 0.0 { -a_abs } else { a_abs };
                    ProfileSpan::bend_pt(center, r, a, up)
                }
            };
            return Some((ix, pt));
        }
    }
    None
}

fn insert_between(lp: &mut Vec<TopoId>, a: TopoId, b: TopoId, mid: TopoId) {
    let n = lp.len();
    for i in 0..n {
        let j = (i + 1) % n;
        if (lp[i] == a && lp[j] == b) || (lp[i] == b && lp[j] == a) {
            lp.insert(i + 1, mid);
            return;
        }
    }
}

fn flat_surface_on_cylinder(rim_origin: Vec3, rim_dir: Vec3, base_r: f64, face_out_sign: f64, pt: Vec2, angle: f64, is_top: bool) -> Surface {
    let (mut s, mut c) = libm::sincos(angle);
    if s.abs() < 1e-9 {
        s = 0.0;
        c = c.signum();
    } else if c.abs() < 1e-9 {
        c = 0.0;
        s = s.signum();
    }
    let sign = if is_top { 1.0 } else { -1.0 };
    let origin = rim_origin + rim_dir * pt.x;
    if c == 0.0 {
        Surface::Plane(Plane { origin, normal: rim_dir * (-s.signum() * sign) })
    } else if s == 0.0 {
        Surface::Cylinder(Cylinder {
            origin,
            axis: rim_dir,
            radius: base_r + face_out_sign * pt.y,
            convex: (face_out_sign * c.signum() * sign) > 0.0,
        })
    } else {
        Surface::Cone(Cone {
            origin,
            axis: rim_dir,
            radius: base_r + face_out_sign * pt.y,
            slope: face_out_sign * s / c,
            convex: (face_out_sign * c * sign) > 0.0,
        })
    }
}

fn tip_surface_on_cylinder(rim_origin: Vec3, rim_dir: Vec3, base_r: f64, face_out_sign: f64, pt: Vec2, angle: f64) -> Surface {
    let (mut s, mut c) = libm::sincos(angle);
    if s.abs() < 1e-9 {
        s = 0.0;
        c = c.signum();
    } else if c.abs() < 1e-9 {
        c = 0.0;
        s = s.signum();
    }
    let origin = rim_origin + rim_dir * pt.x;
    if s == 0.0 {
        Surface::Plane(Plane { origin, normal: rim_dir * c.signum() })
    } else if c == 0.0 {
        Surface::Cylinder(Cylinder { origin, axis: rim_dir, radius: base_r + face_out_sign * pt.y, convex: (face_out_sign * s.signum()) > 0.0 })
    } else {
        Surface::Cone(Cone {
            origin,
            axis: rim_dir,
            radius: base_r + face_out_sign * pt.y,
            slope: -face_out_sign * c / s,
            convex: (face_out_sign * s) > 0.0,
        })
    }
}

fn build_cylinder_spans(uv: &[Vec2], radius: f64, thickness: f64) -> Result<(f64, Vec<ProfileSpan>), BrepError> {
    if uv.len() >= 3 {
        return build_profile_spans(uv, radius, thickness);
    }
    if uv.len() != 2 {
        return Err(BrepError::Sketch("flange profile needs at least two points".into()));
    }
    if uv[0].y.abs() > 1e-6 {
        return Err(BrepError::Sketch("the flange profile must start on the sheet face".into()));
    }
    let d = Vec2::new(uv[1].x - uv[0].x, uv[1].y - uv[0].y);
    let len = libm::hypot(d.x, d.y);
    if len <= 1e-6 {
        return Err(BrepError::Degenerate("flange profile segment has zero length".into()));
    }
    let angle = libm::atan2(d.y, d.x);
    let mut spans = Vec::with_capacity(2);
    let mut cur_top = Vec2::new(uv[0].x, 0.0);
    let mut cur_bot = Vec2::new(uv[0].x, -thickness);
    if angle.abs() >= 1e-6 {
        let up = angle > 0.0;
        let (r_top, r_bot) = if up { (radius, radius + thickness) } else { (radius + thickness, radius) };
        let center = if up { Vec2::new(cur_top.x, cur_top.y + r_top) } else { Vec2::new(cur_top.x, cur_top.y - r_top) };
        let span = ProfileSpan::Bend { center, r_top, r_bot, angle0: 0.0, angle1: angle };
        let ([_, t1], [_, b1]) = span.ends();
        spans.push(span);
        cur_top = t1;
        cur_bot = b1;
    }
    if len > 1e-7 {
        let (sa, ca) = libm::sincos(angle);
        let next_top = Vec2::new(cur_top.x + ca * len, cur_top.y + sa * len);
        let next_bot = Vec2::new(cur_bot.x + ca * len, cur_bot.y + sa * len);
        spans.push(ProfileSpan::Flat { top: [cur_top, next_top], bot: [cur_bot, next_bot], angle, len });
    }
    Ok((uv[0].x, spans))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_cylinder_rim_flange(
    feature: TopoId,
    body: &Body,
    path: &FlangePath,
    cyl: Cylinder,
    profile: Option<&Placed>,
    height: f64,
    radius: f64,
    flip: bool,
) -> Result<PathFlange, BrepError> {
    build_cylinder_rim_flange_core(feature, body, path, cyl, None, profile, height, radius, flip)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_cylinder_rim_flange_core(
    feature: TopoId,
    body: &Body,
    path: &FlangePath,
    cyl: Cylinder,
    preset_spans: Option<&[ProfileSpan]>,
    profile: Option<&Placed>,
    height: f64,
    radius: f64,
    flip: bool,
) -> Result<PathFlange, BrepError> {
    if radius <= 0.0 {
        return Err(BrepError::Degenerate("flange bend radius must be positive".into()));
    }
    let half = |h: Ix| body.half_edges()[h as usize];
    let face_of = |h: Ix| body.loops()[half(h).loop_ix as usize].face;
    let axis = unit(cyl.axis);
    let face_out_sign = if cyl.convex { 1.0 } else { -1.0 };

    // Determine cylinder axial extent and which rim (`z_min` or `z_max`) is selected.
    let face_ix = body.faces().binary_search_by_key(&path.face, |f| f.id).map_err(|_| BrepError::LostReference("flange path face".into()))?;
    let mut z_min = f64::INFINITY;
    let mut z_max = f64::NEG_INFINITY;
    for l in body.face_loops(face_ix as Ix) {
        for h in body.loop_half_edges(l) {
            let z = (body.point(half(h).origin) - cyl.origin).dot(axis);
            z_min = z_min.min(z);
            z_max = z_max.max(z);
        }
    }
    let cyl_height = z_max - z_min;
    if cyl_height <= 1e-6 {
        return Err(BrepError::Degenerate("cylindrical sheet has zero height".into()));
    }
    let h0 = *path.half_edges.first().ok_or_else(|| BrepError::Degenerate("empty flange path".into()))?;
    let p0 = body.point(half(h0).origin);
    let z_rim = (p0 - cyl.origin).dot(axis);
    let rim_dir = if (z_rim - z_max).abs() <= (z_rim - z_min).abs() { axis } else { -axis };
    let rim_origin = cyl.origin + axis * z_rim;
    let rad_at = |pt: Vec3| unit(pt - (rim_origin + rim_dir * (pt - rim_origin).dot(rim_dir)));

    // Collect the annular rim wall face(s) to remove and locate the concentric opposite cylinder.
    let mut gone = BTreeSet::new();
    let mut opp_face_ix: Option<Ix> = None;
    let mut opp_cyl_opt: Option<Cylinder> = None;
    for &h in &path.half_edges {
        let wall_face = face_of(half(h).twin);
        let Some(wall_plane) = body.faces()[wall_face as usize].surface.plane() else {
            return Err(BrepError::Unsupported("cylindrical rim flange needs a planar annular rim face".into()));
        };
        if !nearly_parallel(wall_plane.normal, axis) {
            return Err(BrepError::Unsupported("cylindrical rim flange needs an orthogonal rim face".into()));
        }
        gone.insert(wall_face);
        for l in body.face_loops(wall_face) {
            for wh in body.loop_half_edges(l) {
                let adj = face_of(half(wh).twin);
                if adj != face_ix as Ix
                    && let Surface::Cylinder(c) = body.faces()[adj as usize].surface
                    && nearly_parallel(c.axis, axis)
                    && c.convex != cyl.convex
                {
                    opp_face_ix = Some(adj);
                    opp_cyl_opt = Some(c);
                }
            }
        }
    }
    let opp_face_ix = opp_face_ix.ok_or_else(|| BrepError::Unsupported("cylindrical rim flange needs a concentric opposite cylinder face".into()))?;
    let opp_cyl = opp_cyl_opt.ok_or_else(|| BrepError::Unsupported("cylindrical rim flange needs a concentric opposite cylinder face".into()))?;
    let r_in = cyl.radius.min(opp_cyl.radius);
    let r_out = cyl.radius.max(opp_cyl.radius);
    let thickness = r_out - r_in;
    if thickness <= 1e-6 {
        return Err(BrepError::Degenerate("cylindrical sheet has zero thickness".into()));
    }

    // Build profile spans in `(u, v)` where `u` is along `rim_dir` and `v` is along `face_out_sign * radial`.
    let (u_start, spans) = if let Some(preset) = preset_spans {
        (0.0, preset.to_vec())
    } else {
        let uv: Vec<Vec2> = if let Some(sketch) = profile {
            if flip {
                return Err(BrepError::Unsupported("flip is not supported for profile flanges".into()));
            }
            let pts = super::super::flange_profile(body, path, sketch)?;
            let (attach_h, attach_end, _) = super::super::path_profile_attachment(body, path, &pts, sketch.frame[3])
                .ok_or_else(|| BrepError::Sketch("the flange profile must start on the path and lie across it".into()))?;
            let attach_v = half(if attach_end { body.next(attach_h) } else { attach_h }).origin;
            let attach_rad = rad_at(body.point(attach_v));
            let face_out = attach_rad * face_out_sign;
            pts.iter().map(|&p| Vec2::new((p - rim_origin).dot(rim_dir), (p - rim_origin).dot(face_out) - cyl.radius * face_out_sign)).collect()
        } else {
            let dir_v = if flip { -1.0 } else { 1.0 };
            vec![Vec2::new(0.0, 0.0), Vec2::new(0.0, dir_v * height)]
        };
        build_cylinder_spans(&uv, radius, thickness)?
    };
    if u_start < -1e-6 {
        return Err(BrepError::Unsupported("stepped joggle profile on cylindrical rim is not supported".into()));
    }

    // Collect ordered station vertices `(sel_vid, opp_vid)` along `path.half_edges`.
    let mut opp_rim_verts = Vec::new();
    for l in body.face_loops(opp_face_ix) {
        for h in body.loop_half_edges(l) {
            let vid = half(h).origin;
            if (body.point(vid) - rim_origin).dot(rim_dir).abs() < 1e-5 {
                opp_rim_verts.push(vid);
            }
        }
    }
    let find_opp_vid = |rad: Vec3| -> Result<TopoId, BrepError> {
        let target = rim_origin + rad * opp_cyl.radius;
        opp_rim_verts
            .iter()
            .copied()
            .min_by(|&a, &b| {
                let da = body.point(a) - target;
                let db = body.point(b) - target;
                da.dot(da).total_cmp(&db.dot(db))
            })
            .filter(|&v| {
                let d = body.point(v) - target;
                d.dot(d) < 1e-8
            })
            .map(|v| body.vertices()[v as usize].id)
            .ok_or_else(|| BrepError::Degenerate("missing opposite cylinder rim vertex".into()))
    };

    let mut station_rads = Vec::with_capacity(path.half_edges.len() + 1);
    let mut station_tangents = Vec::with_capacity(path.half_edges.len() + 1);
    let mut station_sel = Vec::with_capacity(path.half_edges.len() + 1);
    let mut station_opp = Vec::with_capacity(path.half_edges.len() + 1);
    for &h in &path.half_edges {
        let vid = half(h).origin;
        let rad = rad_at(body.point(vid));
        station_rads.push(rad);
        station_tangents.push(unit(path_direction(body, h, false)));
        station_sel.push(body.vertices()[vid as usize].id);
        station_opp.push(find_opp_vid(rad)?);
    }
    if !path.closed
        && let Some(&last_h) = path.half_edges.last()
    {
        let vid = half(body.next(last_h)).origin;
        let rad = rad_at(body.point(vid));
        station_rads.push(rad);
        station_tangents.push(unit(path_direction(body, last_h, true)));
        station_sel.push(body.vertices()[vid as usize].id);
        station_opp.push(find_opp_vid(rad)?);
    }

    let circ_axis = -rim_dir * face_out_sign;
    let n_edges = path.half_edges.len();
    let sel_face_id = path.face;
    let opp_face_id = body.faces()[opp_face_ix as usize].id;
    let mut rim_segments = Vec::with_capacity(n_edges);
    for i in 0..n_edges {
        let r0 = station_rads[i];
        let r1 = station_rads[(i + 1) % station_rads.len()];
        let mut delta = libm::atan2(r0.cross(r1).dot(circ_axis), r0.dot(r1));
        if delta <= 1e-9 {
            delta += 2.0 * PI;
        }
        rim_segments.push(RimSegment {
            sel_face: sel_face_id,
            opp_face: opp_face_id,
            kind: RimSegKind::Arc {
                center: rim_origin,
                r_sel: cyl.radius,
                r_in,
                r_out,
                rad_0: r0,
                tang_0: circ_axis.cross(r0),
                sweep: delta,
                face_out_sign,
            },
        });
    }

    // Collect profile sample points `top_pts[0..=m]` and `bot_pts[0..=m]`.
    let m = spans.len();
    let mut top_pts = Vec::with_capacity(m + 1);
    let mut bot_pts = Vec::with_capacity(m + 1);
    for (k, &span) in spans.iter().enumerate() {
        let ([t0, t1], [b0, b1]) = span.ends();
        if k == 0 {
            top_pts.push(t0);
            bot_pts.push(b0);
        }
        top_pts.push(t1);
        bot_pts.push(b1);
    }

    // Seed vertices, faces (excluding `gone`), and curves from `body`.
    let mut vertices: Vec<Vertex> = body.vertices().iter().map(|v| Vertex { id: v.id, point: v.point }).collect();
    let mut faces: Vec<FaceSpec> = body
        .faces()
        .iter()
        .enumerate()
        .filter(|&(ix, _)| !gone.contains(&(ix as Ix)))
        .map(|(ix, f)| FaceSpec {
            id: f.id,
            surface: f.surface,
            loops: body
                .face_loops(ix as Ix)
                .map(|l| body.loop_half_edges(l).map(|h| body.vertices()[half(h).origin as usize].id).collect())
                .collect(),
        })
        .collect();
    let mut curves: Vec<CurveSpec> = body
        .edges()
        .iter()
        .filter_map(|e| {
            let c = body.edge_curve(e)?;
            let from = body.vertices()[half(e.half).origin as usize].id;
            let to = body.vertices()[half(body.next(e.half)).origin as usize].id;
            Some(CurveSpec { from, to, curve: c })
        })
        .collect();

    // Build station vertices `st_top[i][k]` and `st_bot[i][k]`.
    let role = |tag: &str, base: TopoId, index: u64| TopoId::derive(tag).id(feature).id(base).index(index).finish();
    let n_st = station_rads.len();
    let mut st_top = Vec::with_capacity(n_st);
    let mut st_bot = Vec::with_capacity(n_st);
    for i in 0..n_st {
        let rad = station_rads[i];
        let mut t_row = Vec::with_capacity(m + 1);
        let mut b_row = Vec::with_capacity(m + 1);
        t_row.push(station_sel[i]);
        b_row.push(station_opp[i]);
        for k in 1..=m {
            let tp = top_pts[k];
            let bp = bot_pts[k];
            let tid = role("cyl_flange.tv", feature, ((i as u64) << 16) | (k as u64));
            let bid = role("cyl_flange.bv", feature, ((i as u64) << 16) | (k as u64));
            vertices.push(Vertex { id: tid, point: rim_origin + rim_dir * tp.x + rad * (cyl.radius + face_out_sign * tp.y) });
            vertices.push(Vertex { id: bid, point: rim_origin + rim_dir * bp.x + rad * (cyl.radius + face_out_sign * bp.y) });
            t_row.push(tid);
            b_row.push(bid);
        }
        st_top.push(t_row);
        st_bot.push(b_row);
    }

    // Emit circumferential arc curves (`k >= 1`) and top/bot/tip faces for each edge segment.
    for i in 0..n_edges {
        let j = (i + 1) % n_st;
        let edge_id = body.edges()[half(path.half_edges[i]).edge as usize].id;
        for k in 1..=m {
            let tp = top_pts[k];
            let bp = bot_pts[k];
            curves.push(arc_spec(st_top[i][k], st_top[j][k], rim_origin + rim_dir * tp.x, circ_axis, cyl.radius + face_out_sign * tp.y));
            curves.push(arc_spec(st_bot[i][k], st_bot[j][k], rim_origin + rim_dir * bp.x, circ_axis, cyl.radius + face_out_sign * bp.y));
        }
        for (k, &span) in spans.iter().enumerate() {
            let (surf_top, surf_bot) = match span {
                ProfileSpan::Bend { center, r_top, r_bot, angle0, angle1 } => {
                    let up = angle1 > angle0;
                    let major = cyl.radius + face_out_sign * center.y;
                    if major <= 1e-6 {
                        return Err(BrepError::Degenerate("bend torus major radius is non-positive".into()));
                    }
                    let t_center = rim_origin + rim_dir * center.x;
                    (
                        Surface::Torus(Torus { center: t_center, axis: rim_dir, major, minor: r_top, convex: !up }),
                        Surface::Torus(Torus { center: t_center, axis: rim_dir, major, minor: r_bot, convex: up }),
                    )
                }
                ProfileSpan::Flat { top, bot, angle, .. } => (
                    flat_surface_on_cylinder(rim_origin, rim_dir, cyl.radius, face_out_sign, top[0], angle, true),
                    flat_surface_on_cylinder(rim_origin, rim_dir, cyl.radius, face_out_sign, bot[0], angle, false),
                ),
            };
            faces.push(FaceSpec {
                id: role("cyl_flange.top", edge_id, k as u64),
                surface: surf_top,
                loops: vec![vec![st_top[j][k], st_top[i][k], st_top[i][k + 1], st_top[j][k + 1]]],
            });
            faces.push(FaceSpec {
                id: role("cyl_flange.bot", edge_id, k as u64),
                surface: surf_bot,
                loops: vec![vec![st_bot[i][k], st_bot[j][k], st_bot[j][k + 1], st_bot[i][k + 1]]],
            });
        }

        // Tip face at free end (`k = m`).
        let last_angle = match spans[m - 1] {
            ProfileSpan::Bend { angle1, .. } => angle1,
            ProfileSpan::Flat { angle, .. } => angle,
        };
        faces.push(FaceSpec {
            id: role("cyl_flange.tip", edge_id, 0),
            surface: tip_surface_on_cylinder(rim_origin, rim_dir, cyl.radius, face_out_sign, top_pts[m], last_angle),
            loops: vec![vec![st_top[j][m], st_top[i][m], st_bot[i][m], st_bot[j][m]]],
        });
    }

    // End caps and meridional bend arc curves when `!path.closed`.
    if !path.closed {
        let mut emit_bend_arcs = |st_idx: usize| {
            let rad = station_rads[st_idx];
            let base_axis = rim_dir.cross(rad * face_out_sign);
            for (k, &span) in spans.iter().enumerate() {
                if let ProfileSpan::Bend { center, r_top, r_bot, angle0, angle1 } = span {
                    let up = angle1 > angle0;
                    let arc_axis = if up { base_axis } else { -base_axis };
                    let c3 = rim_origin + rim_dir * center.x + rad * (cyl.radius + face_out_sign * center.y);
                    curves.push(arc_spec(st_top[st_idx][k], st_top[st_idx][k + 1], c3, arc_axis, r_top));
                    curves.push(arc_spec(st_bot[st_idx][k], st_bot[st_idx][k + 1], c3, arc_axis, r_bot));
                }
            }
        };
        emit_bend_arcs(0);
        emit_bend_arcs(n_st - 1);

        let mut start_loop = Vec::with_capacity(2 * (m + 1));
        start_loop.extend(st_top[0].iter().rev().copied());
        start_loop.extend(st_bot[0].iter().copied());
        faces.push(FaceSpec {
            id: role("cyl_flange.cap", feature, 0),
            surface: Surface::Plane(Plane { origin: rim_origin + station_rads[0] * cyl.radius, normal: -station_tangents[0] }),
            loops: vec![start_loop],
        });

        let last_i = n_st - 1;
        let mut end_loop = Vec::with_capacity(2 * (m + 1));
        end_loop.extend(st_top[last_i].iter().copied());
        end_loop.extend(st_bot[last_i].iter().rev().copied());
        faces.push(FaceSpec {
            id: role("cyl_flange.cap", feature, 1),
            surface: Surface::Plane(Plane { origin: rim_origin + station_rads[last_i] * cyl.radius, normal: station_tangents[last_i] }),
            loops: vec![end_loop],
        });
    }

    // Prune curves and vertices no longer referenced by any remaining face.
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
    curves.retain(|c| active_edges.contains(&(c.from.min(c.to), c.from.max(c.to))));
    let used_verts: BTreeSet<TopoId> = faces.iter().flat_map(|f| f.loops.iter().flatten().copied()).collect();
    vertices.retain(|v| used_verts.contains(&v.id));

    let built = build_with_curves(vertices, faces, curves)?;
    let edges = path.half_edges.iter().map(|&h| body.edges()[half(h).edge as usize].id).collect();
    Ok(PathFlange {
        base: StdArc::new(built.clone()),
        body: built,
        feature,
        face: path.face,
        opposite: Some(body.faces()[opp_face_ix as usize].id),
        path: edges,
        radius,
        thickness,
        height: 0.0,
        angle: FRAC_PI_2,
        closed: path.closed,
        inner_is_selected: !cyl.convex,
        straight: Vec::new(),
        cuts: Vec::new(),
        face_aliases: Vec::new(),
        profile_spans: spans,
        u_start,
        rim_base: Some(RimBase { rim_origin, rim_dir, height: cyl_height, segments: rim_segments, bottom: None }),
    })
}

/// Build a continuous path flange along a planar rim of a bent sheet (`Plane` walls and `Cylinder`
/// bends on one connected sheet side).
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_bent_rim_flange(
    feature: TopoId,
    body: &Body,
    path: &FlangePath,
    profile: Option<&Placed>,
    height: f64,
    radius: f64,
    flip: bool,
) -> Result<PathFlange, BrepError> {
    build_bent_rim_flange_core(feature, body, path, None, profile, height, radius, flip)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_bent_rim_flange_core(
    feature: TopoId,
    body: &Body,
    path: &FlangePath,
    preset_spans: Option<&[ProfileSpan]>,
    profile: Option<&Placed>,
    height: f64,
    radius: f64,
    flip: bool,
) -> Result<PathFlange, BrepError> {
    if radius <= 0.0 {
        return Err(BrepError::Degenerate("flange bend radius must be positive".into()));
    }
    let half = |h: Ix| body.half_edges()[h as usize];
    let face_of = |h: Ix| body.loops()[half(h).loop_ix as usize].face;
    let h0 = *path.half_edges.first().ok_or_else(|| BrepError::Degenerate("empty flange path".into()))?;
    let wall0 = face_of(half(h0).twin);
    let wall0_plane =
        body.faces()[wall0 as usize].surface.plane().ok_or_else(|| BrepError::Unsupported("bent rim flange needs a planar rim face".into()))?;
    let rim_dir = unit(wall0_plane.normal);
    let rim_origin = body.point(half(h0).origin);

    let face_normal_at = |f_ix: Ix, pt: Vec3| -> Result<Vec3, BrepError> {
        match body.faces()[f_ix as usize].surface {
            Surface::Plane(p) => Ok(unit(p.normal)),
            Surface::Cylinder(c) => {
                let ax = unit(c.axis);
                let proj = c.origin + ax * (pt - c.origin).dot(ax);
                let rad = unit(pt - proj);
                Ok(if c.convex { rad } else { -rad })
            }
            _ => Err(BrepError::Unsupported("bent rim flange needs planar walls and cylindrical bends".into())),
        }
    };

    // Inspect each path edge to determine its opposite face, sheet thickness, sheet width, and
    // geometric segment (`Line` or `Arc`).
    let n_edges = path.half_edges.len();
    let mut wall_faces_set = BTreeSet::new();
    let mut sheet_width: Option<f64> = None;
    let mut thickness: Option<f64> = None;
    let mut seg_opp_faces = Vec::with_capacity(n_edges);
    let mut rim_segments = Vec::with_capacity(n_edges);
    let mut station_sel = Vec::with_capacity(n_edges + 1);
    let mut station_opp = Vec::with_capacity(n_edges + 1);
    let mut station_base = Vec::with_capacity(n_edges + 1);
    let mut station_normal = Vec::with_capacity(n_edges + 1);
    let mut station_tangent = Vec::with_capacity(n_edges + 1);

    let find_opp_vertex = |opp_f: Ix, target: Vec3| -> Result<TopoId, BrepError> {
        let mut best: Option<(f64, Ix)> = None;
        for l in body.face_loops(opp_f) {
            for h in body.loop_half_edges(l) {
                let v = half(h).origin;
                let d = body.point(v) - target;
                let d2 = d.dot(d);
                if best.is_none_or(|(bd2, _)| d2 < bd2) {
                    best = Some((d2, v));
                }
            }
        }
        best.filter(|&(d2, _)| d2 < 1e-6)
            .map(|(_, v)| body.vertices()[v as usize].id)
            .ok_or_else(|| BrepError::Degenerate("missing opposite bent sheet rim vertex".into()))
    };

    for &h in &path.half_edges {
        let sel_f = face_of(h);
        let wall_f = face_of(half(h).twin);
        wall_faces_set.insert(wall_f);
        let p_a = body.point(half(h).origin);
        let p_b = body.point(half(body.next(h)).origin);

        // Axial sheet width on `sel_f`.
        let mut z_min = f64::INFINITY;
        let mut z_max = f64::NEG_INFINITY;
        for l in body.face_loops(sel_f) {
            for fh in body.loop_half_edges(l) {
                let z = (body.point(half(fh).origin) - rim_origin).dot(rim_dir);
                z_min = z_min.min(z);
                z_max = z_max.max(z);
            }
        }
        let w = z_max - z_min;
        if w <= 1e-6 {
            return Err(BrepError::Degenerate("bent sheet has zero width".into()));
        }
        match sheet_width {
            None => sheet_width = Some(w),
            Some(prev) if (prev - w).abs() > 1e-3 => {
                return Err(BrepError::Unsupported("bent rim flange currently requires constant sheet width along the path".into()));
            }
            _ => {}
        }

        match body.faces()[sel_f as usize].surface {
            Surface::Plane(p) => {
                let n = unit(p.normal);
                // Locate the opposite parallel plane face sharing an edge with `wall_f` directly
                // across the thickness from `[p_a, p_b]`.
                let mut found_opp: Option<(f64, Ix)> = None;
                for l in body.face_loops(wall_f) {
                    for wh in body.loop_half_edges(l) {
                        let adj = face_of(half(wh).twin);
                        if adj == sel_f {
                            continue;
                        }
                        if let Surface::Plane(op) = body.faces()[adj as usize].surface
                            && nearly_parallel(op.normal, n)
                            && op.normal.dot(n) < 0.0
                        {
                            let wa = body.point(half(wh).origin);
                            let wb = body.point(half(body.next(wh)).origin);
                            let dist_a = (p_a - wa).dot(n);
                            let dist_b = (p_b - wb).dot(n);
                            let match_ab = (p_a - wa - n * dist_a).dot(p_a - wa - n * dist_a) < 1e-6
                                && (p_b - wb - n * dist_b).dot(p_b - wb - n * dist_b) < 1e-6;
                            let dist_a2 = (p_a - wb).dot(n);
                            let dist_b2 = (p_b - wa).dot(n);
                            let match_ba = (p_a - wb - n * dist_a2).dot(p_a - wb - n * dist_a2) < 1e-6
                                && (p_b - wa - n * dist_b2).dot(p_b - wa - n * dist_b2) < 1e-6;
                            if match_ab && dist_a > 1e-6 && (dist_a - dist_b).abs() < 1e-5 && found_opp.is_none_or(|(bd, _)| dist_a < bd) {
                                found_opp = Some((dist_a, adj));
                            } else if match_ba && dist_a2 > 1e-6 && (dist_a2 - dist_b2).abs() < 1e-5 && found_opp.is_none_or(|(bd, _)| dist_a2 < bd) {
                                found_opp = Some((dist_a2, adj));
                            }
                        }
                    }
                }
                let (t, opp_f) =
                    found_opp.ok_or_else(|| BrepError::Unsupported("bent rim flange needs a matching opposite planar sheet face".into()))?;
                match thickness {
                    None => thickness = Some(t),
                    Some(prev) if (prev - t).abs() > 1e-4 => {
                        return Err(BrepError::Degenerate("bent sheet has non-uniform thickness".into()));
                    }
                    _ => {}
                }
                let delta = p_b - p_a;
                let len = delta.dot(delta).sqrt();
                if len <= 1e-6 {
                    return Err(BrepError::Degenerate("bent rim path edge has zero length".into()));
                }
                let tangent = delta * (1.0 / len);
                seg_opp_faces.push(opp_f);
                rim_segments.push(RimSegment {
                    sel_face: body.faces()[sel_f as usize].id,
                    opp_face: body.faces()[opp_f as usize].id,
                    kind: RimSegKind::Line { p0: p_a, tangent, normal: n, len },
                });
                station_sel.push(body.vertices()[half(h).origin as usize].id);
                station_opp.push(find_opp_vertex(opp_f, p_a - n * t)?);
                station_base.push(p_a);
                station_normal.push(n);
                station_tangent.push(tangent);
            }
            Surface::Cylinder(cyl) => {
                let face_out_sign = if cyl.convex { 1.0 } else { -1.0 };
                let center = cyl.origin + rim_dir * (p_a - cyl.origin).dot(rim_dir);
                let mut found_opp: Option<(Cylinder, Ix)> = None;
                for l in body.face_loops(wall_f) {
                    for wh in body.loop_half_edges(l) {
                        let adj = face_of(half(wh).twin);
                        if adj != sel_f
                            && let Surface::Cylinder(oc) = body.faces()[adj as usize].surface
                            && nearly_parallel(oc.axis, rim_dir)
                            && oc.convex != cyl.convex
                        {
                            let oc_center = oc.origin + rim_dir * (p_a - oc.origin).dot(rim_dir);
                            let dc = oc_center - center;
                            if dc.dot(dc) < 1e-6 {
                                found_opp = Some((oc, adj));
                                break;
                            }
                        }
                    }
                    if found_opp.is_some() {
                        break;
                    }
                }
                let (opp_cyl, opp_f) =
                    found_opp.ok_or_else(|| BrepError::Unsupported("bent rim flange needs a concentric opposite bend cylinder".into()))?;
                let r_in = cyl.radius.min(opp_cyl.radius);
                let r_out = cyl.radius.max(opp_cyl.radius);
                let t = r_out - r_in;
                if t <= 1e-6 {
                    return Err(BrepError::Degenerate("bent sheet bend has zero thickness".into()));
                }
                match thickness {
                    None => thickness = Some(t),
                    Some(prev) if (prev - t).abs() > 1e-4 => {
                        return Err(BrepError::Degenerate("bent sheet has non-uniform thickness".into()));
                    }
                    _ => {}
                }
                let rad_0 = unit(p_a - center);
                let rad_1 = unit(p_b - center);
                let circ_axis = -rim_dir * face_out_sign;
                let mut sweep = libm::atan2(rad_0.cross(rad_1).dot(circ_axis), rad_0.dot(rad_1));
                if sweep <= 1e-9 {
                    sweep += 2.0 * PI;
                }
                let tang_0 = circ_axis.cross(rad_0);
                let n0 = rad_0 * face_out_sign;
                seg_opp_faces.push(opp_f);
                rim_segments.push(RimSegment {
                    sel_face: body.faces()[sel_f as usize].id,
                    opp_face: body.faces()[opp_f as usize].id,
                    kind: RimSegKind::Arc { center, r_sel: cyl.radius, r_in, r_out, rad_0, tang_0, sweep, face_out_sign },
                });
                station_sel.push(body.vertices()[half(h).origin as usize].id);
                station_opp.push(find_opp_vertex(opp_f, p_a - n0 * t)?);
                station_base.push(p_a);
                station_normal.push(n0);
                station_tangent.push(tang_0);
            }
            _ => return Err(BrepError::Unsupported("bent rim flange needs planar walls and cylindrical bends".into())),
        }
    }

    let thickness = thickness.ok_or_else(|| BrepError::Degenerate("bent rim path is empty".into()))?;
    let sheet_width = sheet_width.ok_or_else(|| BrepError::Degenerate("bent rim path is empty".into()))?;

    if !path.closed
        && let Some((&last_h, &opp_f)) = path.half_edges.last().zip(seg_opp_faces.last())
    {
        let last_v = half(body.next(last_h)).origin;
        let p_end = body.point(last_v);
        let n_end = face_normal_at(face_of(last_h), p_end)?;
        station_sel.push(body.vertices()[last_v as usize].id);
        station_opp.push(find_opp_vertex(opp_f, p_end - n_end * thickness)?);
        station_base.push(p_end);
        station_normal.push(n_end);
        station_tangent.push(unit(path_direction(body, last_h, true)));
    }

    // Build profile spans in `(u, v)` where `u` is along `rim_dir` and `v` is along the selected
    // side's outward normal at the attachment station.
    let (u_start, spans) = if let Some(preset) = preset_spans {
        (0.0, preset.to_vec())
    } else {
        let uv: Vec<Vec2> = if let Some(sketch) = profile {
            if flip {
                return Err(BrepError::Unsupported("flip is not supported for profile flanges".into()));
            }
            let pts = super::super::flange_profile(body, path, sketch)?;
            let (attach_h, attach_end, _) = super::super::path_profile_attachment(body, path, &pts, sketch.frame[3])
                .ok_or_else(|| BrepError::Sketch("the flange profile must start on the path and lie across it".into()))?;
            let attach_v = half(if attach_end { body.next(attach_h) } else { attach_h }).origin;
            let attach_pt = body.point(attach_v);
            let attach_normal = face_normal_at(face_of(attach_h), attach_pt)?;
            pts.iter().map(|&p| Vec2::new((p - attach_pt).dot(rim_dir), (p - attach_pt).dot(attach_normal))).collect()
        } else {
            let dir_v = if flip { -1.0 } else { 1.0 };
            vec![Vec2::new(0.0, 0.0), Vec2::new(0.0, dir_v * height)]
        };
        build_cylinder_spans(&uv, radius, thickness)?
    };
    if u_start < -1e-6 {
        return Err(BrepError::Unsupported("stepped joggle profile on a bent sheet rim is not supported".into()));
    }

    // Collect profile sample points `top_pts[0..=m]` and `bot_pts[0..=m]`.
    let m = spans.len();
    let mut top_pts = Vec::with_capacity(m + 1);
    let mut bot_pts = Vec::with_capacity(m + 1);
    for (k, &span) in spans.iter().enumerate() {
        let ([t0, t1], [b0, b1]) = span.ends();
        if k == 0 {
            top_pts.push(t0);
            bot_pts.push(b0);
        }
        top_pts.push(t1);
        bot_pts.push(b1);
    }

    // Prepare removed/trimmed rim wall faces.
    let n_st = station_base.len();
    let mut covered_undirected: BTreeSet<(TopoId, TopoId)> = BTreeSet::new();
    for i in 0..n_edges {
        let j = (i + 1) % n_st;
        let (sa, sb) = (station_sel[i], station_sel[j]);
        covered_undirected.insert((sa.min(sb), sa.max(sb)));
        let (oa, ob) = (station_opp[i], station_opp[j]);
        covered_undirected.insert((oa.min(ob), oa.max(ob)));
    }
    if !path.closed {
        let (s0, o0) = (station_sel[0], station_opp[0]);
        covered_undirected.insert((s0.min(o0), s0.max(o0)));
        let (s1, o1) = (station_sel[n_st - 1], station_opp[n_st - 1]);
        covered_undirected.insert((s1.min(o1), s1.max(o1)));
    }

    let role = |tag: &str, base: TopoId, index: u64| TopoId::derive(tag).id(feature).id(base).index(index).finish();
    let mut vertices: Vec<Vertex> = body.vertices().iter().map(|v| Vertex { id: v.id, point: v.point }).collect();
    let mut faces: Vec<FaceSpec> = Vec::with_capacity(body.faces().len() + n_edges * (2 * m + 1) + 2);
    for (ix, f) in body.faces().iter().enumerate() {
        if !wall_faces_set.contains(&(ix as Ix)) {
            faces.push(FaceSpec {
                id: f.id,
                surface: f.surface,
                loops: body
                    .face_loops(ix as Ix)
                    .map(|l| body.loop_half_edges(l).map(|h| body.vertices()[half(h).origin as usize].id).collect())
                    .collect(),
            });
            continue;
        }
        // Keep any uncovered portion of the rim wall face (for partial-rim selections).
        let mut kept_directed: Vec<[TopoId; 2]> = Vec::new();
        for l in body.face_loops(ix as Ix) {
            let vs: Vec<TopoId> = body.loop_half_edges(l).map(|h| body.vertices()[half(h).origin as usize].id).collect();
            for w in 0..vs.len() {
                let a = vs[w];
                let b = vs[(w + 1) % vs.len()];
                if !covered_undirected.contains(&(a.min(b), a.max(b))) {
                    kept_directed.push([a, b]);
                }
            }
        }
        if kept_directed.is_empty() {
            continue;
        }
        if !path.closed {
            let mut in_deg: std::collections::BTreeMap<TopoId, usize> = std::collections::BTreeMap::new();
            let mut out_deg: std::collections::BTreeMap<TopoId, usize> = std::collections::BTreeMap::new();
            for &[a, b] in &kept_directed {
                *out_deg.entry(a).or_default() += 1;
                *in_deg.entry(b).or_default() += 1;
            }
            for &(s, o) in &[(station_sel[0], station_opp[0]), (station_sel[n_st - 1], station_opp[n_st - 1])] {
                let s_in = in_deg.get(&s).copied().unwrap_or(0);
                let s_out = out_deg.get(&s).copied().unwrap_or(0);
                let o_in = in_deg.get(&o).copied().unwrap_or(0);
                let o_out = out_deg.get(&o).copied().unwrap_or(0);
                if s_in > s_out && o_out > o_in {
                    kept_directed.push([s, o]);
                } else if o_in > o_out && s_out > s_in {
                    kept_directed.push([o, s]);
                }
            }
        }
        let rem_loops = super::cut::trace_cycles(&kept_directed)?;
        for (split_ix, lp) in rem_loops.into_iter().enumerate() {
            let fid = if split_ix == 0 { f.id } else { role("cyl_flange.rim_rem", f.id, split_ix as u64) };
            faces.push(FaceSpec { id: fid, surface: f.surface, loops: vec![lp] });
        }
    }

    let mut curves: Vec<CurveSpec> = body
        .edges()
        .iter()
        .filter_map(|e| {
            let c = body.edge_curve(e)?;
            let from = body.vertices()[half(e.half).origin as usize].id;
            let to = body.vertices()[half(body.next(e.half)).origin as usize].id;
            Some(CurveSpec { from, to, curve: c })
        })
        .collect();

    // Build station vertices `st_top[i][k]` and `st_bot[i][k]`.
    let mut st_top = Vec::with_capacity(n_st);
    let mut st_bot = Vec::with_capacity(n_st);
    for i in 0..n_st {
        let base = station_base[i];
        let n = station_normal[i];
        let mut t_row = Vec::with_capacity(m + 1);
        let mut b_row = Vec::with_capacity(m + 1);
        t_row.push(station_sel[i]);
        b_row.push(station_opp[i]);
        for k in 1..=m {
            let tp = top_pts[k];
            let bp = bot_pts[k];
            let tid = role("cyl_flange.tv", feature, ((i as u64) << 16) | (k as u64));
            let bid = role("cyl_flange.bv", feature, ((i as u64) << 16) | (k as u64));
            vertices.push(Vertex { id: tid, point: base + rim_dir * tp.x + n * tp.y });
            vertices.push(Vertex { id: bid, point: base + rim_dir * bp.x + n * bp.y });
            t_row.push(tid);
            b_row.push(bid);
        }
        st_top.push(t_row);
        st_bot.push(b_row);
    }

    // Emit transverse profile bend arcs at every station (`0..n_st`).
    for st_idx in 0..n_st {
        let base = station_base[st_idx];
        let n = station_normal[st_idx];
        let base_axis = rim_dir.cross(n);
        for (k, &span) in spans.iter().enumerate() {
            if let ProfileSpan::Bend { center, r_top, r_bot, angle0, angle1 } = span {
                let up = angle1 > angle0;
                let arc_axis = if up { base_axis } else { -base_axis };
                let c3 = base + rim_dir * center.x + n * center.y;
                curves.push(arc_spec(st_top[st_idx][k], st_top[st_idx][k + 1], c3, arc_axis, r_top));
                curves.push(arc_spec(st_bot[st_idx][k], st_bot[st_idx][k + 1], c3, arc_axis, r_bot));
            }
        }
    }

    // Emit longitudinal curves and top/bot/tip faces for each segment (`Line` or `Arc`).
    for i in 0..n_edges {
        let j = (i + 1) % n_st;
        let edge_id = body.edges()[half(path.half_edges[i]).edge as usize].id;
        match rim_segments[i].kind {
            RimSegKind::Arc { center, r_sel, face_out_sign, .. } => {
                let circ_axis = -rim_dir * face_out_sign;
                for k in 1..=m {
                    let tp = top_pts[k];
                    let bp = bot_pts[k];
                    curves.push(arc_spec(st_top[i][k], st_top[j][k], center + rim_dir * tp.x, circ_axis, r_sel + face_out_sign * tp.y));
                    curves.push(arc_spec(st_bot[i][k], st_bot[j][k], center + rim_dir * bp.x, circ_axis, r_sel + face_out_sign * bp.y));
                }
                for (k, &span) in spans.iter().enumerate() {
                    let (surf_top, surf_bot) = match span {
                        ProfileSpan::Bend { center: bc, r_top, r_bot, angle0, angle1 } => {
                            let up = angle1 > angle0;
                            let major = r_sel + face_out_sign * bc.y;
                            if major <= 1e-6 {
                                return Err(BrepError::Degenerate("bend torus major radius is non-positive".into()));
                            }
                            let t_center = center + rim_dir * bc.x;
                            (
                                Surface::Torus(Torus { center: t_center, axis: rim_dir, major, minor: r_top, convex: !up }),
                                Surface::Torus(Torus { center: t_center, axis: rim_dir, major, minor: r_bot, convex: up }),
                            )
                        }
                        ProfileSpan::Flat { top, bot, angle, .. } => (
                            flat_surface_on_cylinder(center, rim_dir, r_sel, face_out_sign, top[0], angle, true),
                            flat_surface_on_cylinder(center, rim_dir, r_sel, face_out_sign, bot[0], angle, false),
                        ),
                    };
                    faces.push(FaceSpec {
                        id: role("cyl_flange.top", edge_id, k as u64),
                        surface: surf_top,
                        loops: vec![vec![st_top[j][k], st_top[i][k], st_top[i][k + 1], st_top[j][k + 1]]],
                    });
                    faces.push(FaceSpec {
                        id: role("cyl_flange.bot", edge_id, k as u64),
                        surface: surf_bot,
                        loops: vec![vec![st_bot[i][k], st_bot[j][k], st_bot[j][k + 1], st_bot[i][k + 1]]],
                    });
                }
                let last_angle = match spans[m - 1] {
                    ProfileSpan::Bend { angle1, .. } => angle1,
                    ProfileSpan::Flat { angle, .. } => angle,
                };
                faces.push(FaceSpec {
                    id: role("cyl_flange.tip", edge_id, 0),
                    surface: tip_surface_on_cylinder(center, rim_dir, r_sel, face_out_sign, top_pts[m], last_angle),
                    loops: vec![vec![st_top[j][m], st_top[i][m], st_bot[i][m], st_bot[j][m]]],
                });
            }
            RimSegKind::Line { p0, tangent, normal, .. } => {
                for (k, &span) in spans.iter().enumerate() {
                    let (surf_top, surf_bot) = match span {
                        ProfileSpan::Bend { center: bc, r_top, r_bot, angle0, angle1 } => {
                            let up = angle1 > angle0;
                            let c_orig = p0 + rim_dir * bc.x + normal * bc.y;
                            (
                                Surface::Cylinder(Cylinder { origin: c_orig, axis: tangent, radius: r_top, convex: !up }),
                                Surface::Cylinder(Cylinder { origin: c_orig, axis: tangent, radius: r_bot, convex: up }),
                            )
                        }
                        ProfileSpan::Flat { top, bot, angle, .. } => {
                            let (s, c) = libm::sincos(angle);
                            let n_top = unit(normal * c - rim_dir * s);
                            (
                                Surface::Plane(Plane { origin: p0 + rim_dir * top[0].x + normal * top[0].y, normal: n_top }),
                                Surface::Plane(Plane { origin: p0 + rim_dir * bot[0].x + normal * bot[0].y, normal: -n_top }),
                            )
                        }
                    };
                    faces.push(FaceSpec {
                        id: role("cyl_flange.top", edge_id, k as u64),
                        surface: surf_top,
                        loops: vec![vec![st_top[j][k], st_top[i][k], st_top[i][k + 1], st_top[j][k + 1]]],
                    });
                    faces.push(FaceSpec {
                        id: role("cyl_flange.bot", edge_id, k as u64),
                        surface: surf_bot,
                        loops: vec![vec![st_bot[i][k], st_bot[j][k], st_bot[j][k + 1], st_bot[i][k + 1]]],
                    });
                }
                let last_angle = match spans[m - 1] {
                    ProfileSpan::Bend { angle1, .. } => angle1,
                    ProfileSpan::Flat { angle, .. } => angle,
                };
                let (s, c) = libm::sincos(last_angle);
                let tip_n = unit(rim_dir * c + normal * s);
                faces.push(FaceSpec {
                    id: role("cyl_flange.tip", edge_id, 0),
                    surface: Surface::Plane(Plane { origin: p0 + rim_dir * top_pts[m].x + normal * top_pts[m].y, normal: tip_n }),
                    loops: vec![vec![st_top[j][m], st_top[i][m], st_bot[i][m], st_bot[j][m]]],
                });
            }
        }
    }

    // End caps when `!path.closed`.
    if !path.closed {
        let mut start_loop = Vec::with_capacity(2 * (m + 1));
        start_loop.extend(st_top[0].iter().rev().copied());
        start_loop.extend(st_bot[0].iter().copied());
        faces.push(FaceSpec {
            id: role("cyl_flange.cap", feature, 0),
            surface: Surface::Plane(Plane { origin: station_base[0], normal: -station_tangent[0] }),
            loops: vec![start_loop],
        });

        let last_i = n_st - 1;
        let mut end_loop = Vec::with_capacity(2 * (m + 1));
        end_loop.extend(st_top[last_i].iter().copied());
        end_loop.extend(st_bot[last_i].iter().rev().copied());
        faces.push(FaceSpec {
            id: role("cyl_flange.cap", feature, 1),
            surface: Surface::Plane(Plane { origin: station_base[last_i], normal: station_tangent[last_i] }),
            loops: vec![end_loop],
        });
    }

    // Prune curves and vertices no longer referenced by any remaining face.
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
    curves.retain(|c| active_edges.contains(&(c.from.min(c.to), c.from.max(c.to))));
    let used_verts: BTreeSet<TopoId> = faces.iter().flat_map(|f| f.loops.iter().flatten().copied()).collect();
    vertices.retain(|v| used_verts.contains(&v.id));

    let built = build_with_curves(vertices, faces, curves)?;
    let edges = path.half_edges.iter().map(|&h| body.edges()[half(h).edge as usize].id).collect();
    let opp_first = rim_segments[0].opp_face;
    Ok(PathFlange {
        base: StdArc::new(built.clone()),
        body: built,
        feature,
        face: path.face,
        opposite: Some(opp_first),
        path: edges,
        radius,
        thickness,
        height: 0.0,
        angle: FRAC_PI_2,
        closed: path.closed,
        inner_is_selected: true,
        straight: Vec::new(),
        cuts: Vec::new(),
        face_aliases: Vec::new(),
        profile_spans: spans,
        u_start,
        rim_base: Some(RimBase { rim_origin, rim_dir, height: sheet_width, segments: rim_segments, bottom: None }),
    })
}
