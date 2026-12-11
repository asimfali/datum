//! Neutral blank for a right-angle boundary flange.

use std::f64::consts::{FRAC_1_SQRT_2, FRAC_PI_2, TAU};

use datum_brep::{BrepError, Curve, Ix, ProfileArc, ProfileLoop, TopoId, segments_touch};
use datum_math::{Arc2, Carrier, Vec2, Vec3, crossings, segment_touches_arc};

use super::{PathFlange, path_direction, unit};
use crate::sketch::face_plane;
use crate::unfold::{BendDirection, Flat, FlatPiece, arc_piece, bounds, neutral};

#[derive(Clone, Copy)]
struct Segment {
    id: TopoId,
    ends: [Vec2; 2],
    arc: Option<(ProfileArc, f64)>,
}

impl Segment {
    fn piece(self) -> FlatPiece {
        let [a, b] = self.ends;
        let Some((arc, radius)) = self.arc else { return FlatPiece::Line(a, b) };
        let FlatPiece::Arc { center, start, end, .. } = arc_piece(arc.center, a, b, arc.ccw) else { unreachable!() };
        FlatPiece::Arc { center, radius, start, end }
    }

    fn carrier(self) -> Carrier {
        match self.arc {
            Some((arc, radius)) => Carrier::Circle(arc.center, radius),
            None => Carrier::Line(self.ends[0], self.ends[1]),
        }
    }
}

impl PathFlange {
    pub(crate) fn unfold(&self, view: Option<&str>, back: bool, k: f64) -> Result<Flat, BrepError> {
        if !(0.0..=1.0).contains(&k) {
            return Err(BrepError::Degenerate(format!("a K-factor lies between 0 and 1, got {k}")));
        }
        if let Some(rim) = &self.rim_base {
            let x_bounds_for = |kf: f64| -> (f64, Vec<f64>) {
                let mut acc = 0.0;
                let mut bx = Vec::with_capacity(rim.segments.len() + 1);
                bx.push(0.0);
                for seg in &rim.segments {
                    acc += match seg.kind {
                        super::RimSegKind::Line { len, .. } => len,
                        super::RimSegKind::Arc { r_in, r_out, sweep, .. } => neutral(r_in, r_out, kf) * sweep,
                    };
                    bx.push(acc);
                }
                (acc, bx)
            };
            let y_bounds_for = |kf: f64| {
                let n_bot = rim.bottom.as_ref().map_or(0, |b| b.spans.len());
                let mut bounds_y = Vec::with_capacity(n_bot + self.profile_spans.len() + 2);
                bounds_y.push(0.0);
                let mut bot_bend_y = Vec::new();
                let mut y_sheet_0 = 0.0;
                if let Some(bot) = &rim.bottom {
                    let mut span_lens = Vec::with_capacity(bot.spans.len());
                    for &span in &bot.spans {
                        let len = match span {
                            super::profile::ProfileSpan::Bend { r_top, r_bot, angle0, angle1, .. } => {
                                (angle1 - angle0).abs() * neutral(r_top.min(r_bot), r_top.max(r_bot), kf)
                            }
                            super::profile::ProfileSpan::Flat { len, .. } => len,
                        };
                        span_lens.push(len);
                    }
                    for (&span, &len) in bot.spans.iter().rev().zip(span_lens.iter().rev()) {
                        if let super::profile::ProfileSpan::Bend { r_top, r_bot, .. } = span {
                            bot_bend_y.push((y_sheet_0 + 0.5 * len, r_top < r_bot));
                        }
                        y_sheet_0 += len;
                        bounds_y.push(y_sheet_0);
                    }
                }
                let mut y_cur = y_sheet_0 + rim.height;
                bounds_y.push(y_cur);
                let mut top_bend_y = Vec::new();
                for span in &self.profile_spans {
                    match *span {
                        super::profile::ProfileSpan::Bend { r_top, r_bot, angle0, angle1, .. } => {
                            let r_n = neutral(r_top.min(r_bot), r_top.max(r_bot), kf);
                            let ba = (angle1 - angle0).abs() * r_n;
                            top_bend_y.push((y_cur + 0.5 * ba, r_top < r_bot));
                            y_cur += ba;
                        }
                        super::profile::ProfileSpan::Flat { len, .. } => {
                            y_cur += len;
                        }
                    }
                    bounds_y.push(y_cur);
                }
                (y_sheet_0, y_cur, bounds_y, top_bend_y, bot_bend_y)
            };

            let (total_x, x_bounds_k) = x_bounds_for(k);
            let (y_sheet_0, total_h, y_bounds_k, top_bend_y, bot_bend_y) = y_bounds_for(k);
            let p = [Vec2::new(0.0, 0.0), Vec2::new(total_x, 0.0), Vec2::new(total_x, total_h), Vec2::new(0.0, total_h)];
            let mut segments: Vec<Segment> = (0..4)
                .map(|i| Segment {
                    id: TopoId::derive("cyl_flange.flat").id(self.feature).index(i as u64).finish(),
                    ends: [p[i], p[(i + 1) % 4]],
                    arc: None,
                })
                .collect();

            let remap_1d = |v: f64, src: &[f64], dst: &[f64]| -> f64 {
                for b in 0..src.len() - 1 {
                    let (c0, c1) = (src[b], src[b + 1]);
                    if v <= c1 + 1e-7 || b + 2 == src.len() {
                        let (k0, k1) = (dst[b], dst[b + 1]);
                        let t = if (c1 - c0).abs() > 1e-12 { (v - c0) / (c1 - c0) } else { 0.0 };
                        return k0 + t * (k1 - k0);
                    }
                }
                v
            };

            let mut inner_loops: Vec<Vec<Segment>> = Vec::new();
            for cut in &self.cuts {
                let (_, x_bounds_c) = x_bounds_for(cut.k_factor);
                let (_, _, y_bounds_c, _, _) = y_bounds_for(cut.k_factor);
                let k_changed = (k - cut.k_factor).abs() > 1e-12;
                let remap_pt = |pt: Vec2| -> Vec2 {
                    let x = if k_changed { remap_1d(pt.x, &x_bounds_c, &x_bounds_k) } else { pt.x };
                    let y = if k_changed { remap_1d(pt.y, &y_bounds_c, &y_bounds_k) } else { pt.y };
                    Vec2::new(if back { total_x - x } else { x }, y)
                };

                for (lp_ix, lp) in cut.loops.iter().enumerate() {
                    let mut cut_segs: Vec<Segment> = lp
                        .edges
                        .iter()
                        .enumerate()
                        .map(|(e_ix, e)| {
                            let ends = e.ends.map(remap_pt);
                            let arc = e.arc.map(|(center, ccw)| {
                                let c = remap_pt(center);
                                let radius = libm::hypot(ends[0].x - c.x, ends[0].y - c.y);
                                (ProfileArc { center: c, ccw: if back { !ccw } else { ccw } }, radius)
                            });
                            Segment {
                                id: TopoId::derive("cyl_flange.flat_cut").id(cut.feature).index(((lp_ix as u64) << 16) | (e_ix as u64)).finish(),
                                ends,
                                arc,
                            }
                        })
                        .collect();
                    if back {
                        cut_segs.reverse();
                        for s in &mut cut_segs {
                            s.ends.reverse();
                            if let Some((a, _)) = &mut s.arc {
                                a.ccw = !a.ccw;
                            }
                        }
                    }
                    if !subtract_notch_from_outline(&mut segments, &cut_segs) {
                        inner_loops.push(cut_segs);
                    }
                }
            }

            let mut outer = 0..segments.len();
            let (mut pieces, mut ids, mut ends) =
                (Vec::with_capacity(segments.len()), Vec::with_capacity(segments.len()), Vec::with_capacity(outer.len()));
            for (i, segment) in segments.into_iter().enumerate() {
                let piece = segment.piece();
                if outer.contains(&i) {
                    ends.push(if segment.arc.is_some_and(|(a, _)| !a.ccw) { [segment.ends[1], segment.ends[0]] } else { segment.ends });
                }
                pieces.push(piece);
                ids.push(segment.id);
            }
            if let Some(whole) = crate::unfold::circle(pieces.iter()) {
                let min_id = ids.iter().copied().min().unwrap_or(self.feature);
                let start_pt = ends[0][0];
                pieces = vec![whole];
                ids = vec![min_id];
                ends = vec![[start_pt; 2]];
                outer = 0..1;
            }
            for loop_segs in inner_loops {
                let loop_pieces: Vec<FlatPiece> = loop_segs.iter().map(|s| s.piece()).collect();
                let loop_ids: Vec<TopoId> = loop_segs.iter().map(|s| s.id).collect();
                if let Some(whole) = crate::unfold::circle(loop_pieces.iter()) {
                    pieces.push(whole);
                    if let Some(&id) = loop_ids.first() {
                        ids.push(id);
                    }
                } else {
                    pieces.extend(loop_pieces);
                    ids.extend(loop_ids);
                }
            }

            let mut guide_pieces = Vec::with_capacity(top_bend_y.len() + bot_bend_y.len() + rim.segments.len());
            let mut refs = Vec::with_capacity(top_bend_y.len() + bot_bend_y.len() + rim.segments.len());
            let mut directions = Vec::with_capacity(guide_pieces.capacity());
            for (ix, &(y, inner_top)) in top_bend_y.iter().enumerate() {
                let a = Vec2::new(0.0, y);
                let b = Vec2::new(total_x, y);
                guide_pieces.push(FlatPiece::Line(a, b));
                directions.push(BendDirection::from_inner_side(inner_top != back));
                refs.push((TopoId::derive("cyl_flange.flat_bend").id(self.feature).index(ix as u64).finish(), [a, b]));
            }
            if let Some(bot) = &rim.bottom {
                for (ix, &(y, inner_top)) in bot_bend_y.iter().enumerate() {
                    let a = Vec2::new(0.0, y);
                    let b = Vec2::new(total_x, y);
                    guide_pieces.push(FlatPiece::Line(a, b));
                    directions.push(BendDirection::from_inner_side(inner_top != back));
                    refs.push((TopoId::derive("cyl_flange.flat_bot_bend").id(bot.feature).index(ix as u64).finish(), [a, b]));
                }
            }
            if rim.has_lines() {
                for (seg_ix, seg) in rim.segments.iter().enumerate() {
                    if let super::RimSegKind::Arc { face_out_sign, .. } = seg.kind {
                        let x_mid = 0.5 * (x_bounds_k[seg_ix] + x_bounds_k[seg_ix + 1]);
                        let x = if back { total_x - x_mid } else { x_mid };
                        let a = Vec2::new(x, y_sheet_0);
                        let b = Vec2::new(x, y_sheet_0 + rim.height);
                        guide_pieces.push(FlatPiece::Line(a, b));
                        directions.push(BendDirection::from_inner_side((face_out_sign < 0.0) != back));
                        refs.push((TopoId::derive("cyl_flange.flat_main_bend").id(self.feature).index(seg_ix as u64).finish(), [a, b]));
                    }
                }
            }

            let home_face = if back { self.opposite.unwrap_or(self.face) } else { self.face };
            let home_frame = if back {
                [Vec3::new(total_x, 0.0, 0.0), Vec3::new(-1.0, 0.0, 0.0), Vec3::new(0.0, 1.0, 0.0), Vec3::new(0.0, 0.0, -1.0)]
            } else {
                [Vec3::ZERO, Vec3::new(1.0, 0.0, 0.0), Vec3::new(0.0, 1.0, 0.0), Vec3::new(0.0, 0.0, 1.0)]
            };
            let mut flat = Flat::new(pieces, ids, Vec2::new(total_x, total_h), Vec::new(), Vec::new(), (outer, ends), Some((home_face, home_frame)))
                .with_bend_curves(guide_pieces);
            flat.bend_curve_refs = refs;
            flat.bend_curve_directions = directions;
            flat.k_factor = k;
            flat.planes.extend(flat.frame);
            return Ok(flat);
        }
        let body = &*self.base;
        let opposite = self.opposite.ok_or_else(|| BrepError::Unsupported("unfold: a path flange needs two continuous planar sides".into()))?;
        let faces = [self.face, opposite];
        let chosen = face_plane(body, &format!("{:?}", self.face))?;
        let direction = [chosen.normal.z, chosen.normal.y, chosen.normal.x].into_iter().find(|&v| v != 0.0).unwrap_or(1.0);
        let home = match view {
            Some(face) => TopoId::parse(face)
                .filter(|id| faces.contains(id))
                .ok_or_else(|| BrepError::Unsupported("unfold: choose a planar side of the original sheet for a path flange".into()))?,
            None => faces[usize::from(back == (direction > 0.0))],
        };
        let plane = face_plane(body, &format!("{home:?}"))?;
        let (origin, normal) = (plane.origin, plane.normal);
        let up = Vec3::new(0.0, 0.0, 1.0);
        let y = if normal.cross(up) == Vec3::ZERO { Vec3::new(0.0, 1.0, 0.0) } else { unit(up - normal * up.dot(normal)) };
        let x = y.cross(normal);
        let face_index =
            body.faces().binary_search_by_key(&self.face, |face| face.id).map_err(|_| BrepError::LostReference("path flange sheet face".into()))?;
        let face = &body.faces()[face_index];
        let half = |h: Ix| body.half_edges()[h as usize];
        let edge = |h: Ix| &body.edges()[half(h).edge as usize];
        let start = body
            .face_loops(face_index as Ix)
            .flat_map(|l| body.loop_half_edges(l))
            .find(|&h| edge(h).id == self.path[0])
            .ok_or_else(|| BrepError::LostReference("path flange's first edge".into()))?;
        let loop_ix = half(start).loop_ix;
        let project = |p: Vec3| {
            let p = p - origin;
            Vec2::new(p.dot(x), p.dot(y))
        };
        let point = |h| body.point(half(h).origin);
        let end_normal = |h, at_end| unit(path_direction(body, h, at_end)).cross(chosen.normal);
        let make = |h: Ix, ends: [Vec3; 2], offset: f64| -> Result<Segment, BrepError> {
            let e = edge(h);
            let arc = match body.edge_curve(e) {
                None => None,
                Some(Curve::Arc(a)) => {
                    let ccw = (a.axis.dot(normal) > 0.0) == (h == e.half);
                    let towards_center = (end_normal(h, false).dot(a.center - point(h))) > 0.0;
                    let radius = a.radius + if towards_center { -offset } else { offset };
                    if radius <= 0.0 {
                        return Err(BrepError::Degenerate("unfold: path flange crosses a turn's centre".into()));
                    }
                    Some((ProfileArc { center: project(a.center), ccw }, radius))
                }
                _ => return Err(BrepError::Unsupported("unfold: a path flange blank needs straight or circular sheet boundaries".into())),
            };
            Ok(Segment { id: e.id, ends: ends.map(project), arc })
        };
        let (bend_offsets, width) = if self.profile_spans.is_empty() {
            let r = neutral(self.radius, self.radius + self.thickness, k);
            let right_angle = crate::sketch::within_rounding((self.angle - FRAC_PI_2).abs(), 1.0);
            let allowance = if right_angle { FRAC_PI_2 } else { self.angle } * r;
            // The neutral mid-angle trace lies at r*sin(angle/2) from the base in plan. Use that
            // offset for its length, and the full transverse allowance for the occupied width.
            let mid = if right_angle { FRAC_1_SQRT_2 } else { libm::sin(0.5 * self.angle) } * r;
            (vec![(mid, self.inner_is_selected)], allowance + self.height)
        } else {
            let mut acc = self.u_start;
            let mut mids = Vec::new();
            for span in &self.profile_spans {
                match *span {
                    super::profile::ProfileSpan::Bend { r_top, r_bot, angle0, angle1, .. } => {
                        let theta = (angle1 - angle0).abs();
                        let rn = neutral(r_top.min(r_bot), r_top.max(r_bot), k);
                        mids.push((acc + rn * libm::sin(0.5 * theta), r_top < r_bot));
                        acc += theta * rn;
                    }
                    super::profile::ProfileSpan::Flat { len, .. } => {
                        acc += len;
                    }
                }
            }
            (mids, acc)
        };
        let mut offsets = Vec::with_capacity(self.path.len() + 1);
        let mut h = start;
        for &id in &self.path {
            if edge(h).id != id {
                return Err(BrepError::LostReference("path flange boundary order".into()));
            }
            offsets.push(h);
            h = body.next(h);
        }
        let far_end = h;
        let last = offsets[offsets.len() - 1];
        let stations: Vec<_> = offsets
            .iter()
            .enumerate()
            .map(|(i, &h)| {
                let prev = if self.closed && i == 0 { Some(offsets[offsets.len() - 1]) } else { i.checked_sub(1).map(|j| offsets[j]) };
                let outward = prev
                    .filter(|&before| body.edge_arc(edge(before)).is_some())
                    .map_or_else(|| end_normal(h, false), |before| end_normal(before, true));
                (point(h), outward)
            })
            .chain(std::iter::once((point(far_end), end_normal(last, true))))
            .collect();
        let at = |i: usize, d: f64| stations[i].0 + stations[i].1 * d;
        let mut guide_groups: Vec<Vec<Segment>> = Vec::with_capacity(bend_offsets.len());
        for &(mid_off, _) in &bend_offsets {
            let mut group = Vec::with_capacity(offsets.len());
            for (i, &h) in offsets.iter().enumerate() {
                group.push(make(h, [at(i, mid_off), at(i + 1, mid_off)], mid_off)?);
            }
            guide_groups.push(group);
        }
        let mut rim = Vec::with_capacity(offsets.len());
        for (i, h) in offsets.into_iter().enumerate() {
            rim.push(make(h, [at(i, width), at(i + 1, width)], width)?);
        }
        let mut replacement = if self.closed {
            rim
        } else {
            let mut rest = Vec::new();
            while h != start {
                let next = body.next(h);
                rest.push(make(h, [point(h), point(next)], 0.0)?);
                h = next;
            }
            let end0 = project(stations[0].0);
            let end1 = project(point(far_end));
            let mut replacement = Vec::with_capacity(rim.len() + 2);
            if let Some(hit) = trim_joint(rim[0], rest[rest.len() - 1], false)? {
                rim[0].ends[0] = hit;
                let last_rest = rest.len() - 1;
                rest[last_rest].ends[1] = hit;
            } else {
                replacement.push(Segment {
                    id: TopoId::derive("path_flange.flat_end").id(self.feature).id(self.path[0]).index(0).finish(),
                    ends: [end0, rim[0].ends[0]],
                    arc: None,
                });
            }
            let last_rim = rim.len() - 1;
            let cap = if let Some(hit) = trim_joint(rim[last_rim], rest[0], true)? {
                rim[last_rim].ends[1] = hit;
                rest[0].ends[0] = hit;
                None
            } else {
                Some(Segment {
                    id: TopoId::derive("path_flange.flat_end").id(self.feature).id(self.path[last_rim]).index(1).finish(),
                    ends: [rim[last_rim].ends[1], end1],
                    arc: None,
                })
            };
            replacement.extend(rim);
            replacement.extend(cap);
            replacement.extend(rest);
            replacement
        };
        let same_side = normal.dot(chosen.normal) > 0.0;
        let mut extra_guides = Vec::new();
        self.develop_panel_flanges(&mut replacement, &mut extra_guides, same_side, k);
        check_loop(&replacement)?;
        let read_loop = |l| body.loop_half_edges(l).map(|h| make(h, [point(h), point(body.next(h))], 0.0)).collect::<Result<Vec<_>, _>>();
        let outline = if loop_ix == face.first_loop {
            std::mem::take(&mut replacement)
        } else {
            let mut outline = read_loop(face.first_loop)?;
            if self.develop_panel_flanges(&mut outline, &mut extra_guides, same_side, k) {
                check_loop(&outline)?;
            }
            outline
        };
        let mut segments = outline;
        let mut inner_loops: Vec<Vec<Segment>> = Vec::new();
        for l in body.face_loops(face_index as Ix).skip(1) {
            if l == loop_ix {
                segments.append(&mut replacement);
            } else {
                let mut inner = read_loop(l)?;
                if self.develop_panel_flanges(&mut inner, &mut extra_guides, same_side, k) {
                    check_loop(&inner)?;
                }
                inner_loops.push(inner);
            }
        }
        self.append_cut_segments(&mut segments, &mut inner_loops, &project, same_side, k)?;
        let mut outer = 0..segments.len();
        let (mut pieces, mut ids, mut ends) =
            (Vec::with_capacity(segments.len()), Vec::with_capacity(segments.len()), Vec::with_capacity(outer.len()));
        for (i, segment) in segments.into_iter().enumerate() {
            let piece = segment.piece();
            if outer.contains(&i) {
                ends.push(if segment.arc.is_some_and(|(a, _)| !a.ccw) { [segment.ends[1], segment.ends[0]] } else { segment.ends });
            }
            pieces.push(piece);
            ids.push(segment.id);
        }
        if let Some(whole) = crate::unfold::circle(pieces.iter()) {
            let min_id = ids.iter().copied().min().unwrap_or(self.feature);
            let start_pt = ends[0][0];
            pieces = vec![whole];
            ids = vec![min_id];
            ends = vec![[start_pt; 2]];
            outer = 0..1;
        }
        for loop_segs in inner_loops {
            let loop_pieces: Vec<FlatPiece> = loop_segs.iter().map(|s| s.piece()).collect();
            let loop_ids: Vec<TopoId> = loop_segs.iter().map(|s| s.id).collect();
            if let Some(whole) = crate::unfold::circle(loop_pieces.iter()) {
                pieces.push(whole);
                if let Some(&id) = loop_ids.first() {
                    ids.push(id);
                }
            } else {
                pieces.extend(loop_pieces);
                ids.extend(loop_ids);
            }
        }
        let (lo, hi) = bounds(pieces.iter().flat_map(FlatPiece::key_points));
        let shift = |p: Vec2| Vec2::new(p.x - lo.x, p.y - lo.y);
        let ends = ends.into_iter().map(|p| p.map(shift)).collect();
        let pieces = pieces.into_iter().map(|p| p.shifted(lo)).collect();
        let mut guide_pieces = Vec::new();
        let mut refs = Vec::new();
        let bend_ref_id = |seg_id: TopoId, bend_ix: usize| {
            let d = TopoId::derive("path_flange.flat_bend").id(self.feature).id(seg_id);
            if bend_ix == 0 { d.finish() } else { d.index(bend_ix as u64).finish() }
        };
        let mut directions = Vec::new();
        for (bend_ix, (group, &(_, inner_selected))) in guide_groups.iter().zip(&bend_offsets).enumerate() {
            let direction = BendDirection::from_inner_side(inner_selected == same_side);
            let pieces_b: Vec<FlatPiece> = group.iter().map(|p| p.piece().shifted(lo)).collect();
            if let Some(whole) = crate::unfold::circle(pieces_b.iter()) {
                let min_id = group.iter().map(|s| s.id).min().unwrap_or(self.feature);
                let start_pt = shift(group[0].ends[0]);
                guide_pieces.push(whole);
                refs.push((bend_ref_id(min_id, bend_ix), [start_pt; 2]));
                directions.push(direction);
            } else {
                for (s, p) in group.iter().zip(pieces_b) {
                    let mut ends = s.ends.map(shift);
                    if s.arc.is_some_and(|(arc, _)| !arc.ccw) {
                        ends.reverse();
                    }
                    guide_pieces.push(p);
                    refs.push((bend_ref_id(s.id, bend_ix), ends));
                    directions.push(direction);
                }
            }
        }
        for (s, direction) in &extra_guides {
            let mut ends = s.ends.map(shift);
            if s.arc.is_some_and(|(arc, _)| !arc.ccw) {
                ends.reverse();
            }
            guide_pieces.push(s.piece().shifted(lo));
            refs.push((bend_ref_id(s.id, 0), ends));
            directions.push(*direction);
        }
        let guides = guide_pieces;
        let home = Some((home, [origin + x * lo.x + y * lo.y, x, y, normal]));
        let mut flat =
            Flat::new(pieces, ids, Vec2::new(hi.x - lo.x, hi.y - lo.y), Vec::new(), Vec::new(), (outer, ends), home).with_bend_curves(guides);
        flat.bend_curve_refs = refs;
        flat.bend_curve_directions = directions;
        flat.k_factor = k;
        flat.planes.extend(flat.frame);
        Ok(flat)
    }

    fn develop_panel_flanges(&self, outline: &mut Vec<Segment>, guides: &mut Vec<(Segment, BendDirection)>, same_side: bool, k: f64) -> bool {
        if !outline.iter().any(|piece| self.straight.iter().any(|f| f.edge == piece.id)) {
            return false;
        }
        let old = std::mem::take(outline);
        outline.reserve(old.len() + 2 * self.straight.len());
        for piece in old {
            let Some(f) = self.straight.iter().find(|f| f.edge == piece.id) else {
                outline.push(piece);
                continue;
            };
            let [a, b] = piece.ends;
            let length = libm::hypot(b.x - a.x, b.y - a.y);
            let sign = if same_side { 1.0 } else { -1.0 };
            let dx = sign * (b.y - a.y) / length;
            let dy = -sign * (b.x - a.x) / length;
            let shift = |p: Vec2, d: f64| Vec2::new(p.x + dx * d, p.y + dy * d);
            let allowance = f.angle * neutral(f.radius, f.radius + self.thickness, k);
            let width = allowance + f.wall;
            let far = piece.ends.map(|p| shift(p, width));
            let id = |tag, index| TopoId::derive(tag).id(f.feature).id(f.edge).index(index).finish();
            guides.push((
                Segment { id: id("panel_flange.bend", 0), ends: piece.ends.map(|p| shift(p, allowance * 0.5)), arc: None },
                BendDirection::from_inner_side(f.inner_is_selected == same_side),
            ));
            outline.extend([
                Segment { id: id("panel_flange.cap", 0), ends: [a, far[0]], arc: None },
                Segment { ends: far, ..piece },
                Segment { id: id("panel_flange.cap", 1), ends: [far[1], b], arc: None },
            ]);
        }
        true
    }

    fn append_cut_segments(
        &self,
        outline: &mut Vec<Segment>,
        inner_loops: &mut Vec<Vec<Segment>>,
        project: &dyn Fn(Vec3) -> Vec2,
        same_side: bool,
        k: f64,
    ) -> Result<(), BrepError> {
        if self.cuts.is_empty() {
            return Ok(());
        }
        let canon = super::cut::canonical_frame(&self.base, self.face)?;
        let to_3d = |q: Vec2| canon[0] + canon[1] * q.x + canon[2] * q.y;
        let to_view = |q: Vec2| project(to_3d(q));
        let strip_layout = super::cut::StripLayout::new(self, &canon, k)?;
        for cut in &self.cuts {
            let exact = (cut.k_factor - k).abs() <= 1e-12;
            let from_layout = (!exact).then(|| super::cut::StripLayout::new(self, &canon, cut.k_factor)).transpose()?;
            for (loop_ix, cut_loop) in cut.loops.iter().enumerate() {
                let mut loop_segs = Vec::new();
                if let Some(from_layout) = from_layout.as_ref().filter(|_| cut_loop.touches_bend_or_wall) {
                    let mut chord_ix = 0u64;
                    for edge in &cut_loop.edges {
                        let steps = if edge.arc.is_some() { 16 } else { 8 };
                        let pts = super::cut::sample_edge_points(*edge, steps);
                        let mapped: Vec<Vec2> = pts.into_iter().map(|p| to_view(from_layout.remap_point(p, &strip_layout))).collect();
                        for w in mapped.windows(2) {
                            let id = TopoId::derive("path_flange.flat_cut").id(cut.feature).index((loop_ix as u64) << 32 | chord_ix).finish();
                            chord_ix += 1;
                            loop_segs.push(Segment { id, ends: [w[0], w[1]], arc: None });
                        }
                    }
                } else {
                    for (edge_ix, edge) in cut_loop.edges.iter().enumerate() {
                        let id = TopoId::derive("path_flange.flat_cut").id(cut.feature).index((loop_ix as u64) << 32 | edge_ix as u64).finish();
                        let ends = edge.ends.map(to_view);
                        let arc = edge.arc.map(|(center, ccw)| {
                            let c = to_view(center);
                            let radius = libm::hypot(ends[0].x - c.x, ends[0].y - c.y);
                            (ProfileArc { center: c, ccw: if same_side { ccw } else { !ccw } }, radius)
                        });
                        loop_segs.push(Segment { id, ends, arc });
                    }
                }
                if !subtract_notch_from_outline(outline, &loop_segs) {
                    inner_loops.push(loop_segs);
                }
            }
        }
        Ok(())
    }
}

// At the oblique end of a run, the developed rim can extend into the parent panel. Keep the
// panel and splice the two outlines at their intersection. The neutral trace stays untrimmed.
fn trim_joint(rim: Segment, boundary: Segment, end: bool) -> Result<Option<Vec2>, BrepError> {
    let [a, b] = boundary.ends;
    let at = rim.arc.map(|(arc, _)| {
        let [from, to] = if arc.ccw { rim.ends } else { [rim.ends[1], rim.ends[0]] };
        Arc2 { center: arc.center, from, to }
    });
    let touches = match (at, boundary.arc) {
        (None, None) => segments_touch(rim.ends[0], rim.ends[1], a, b),
        (Some(arc), None) => segment_touches_arc(a, b, &arc),
        (None, Some((arc, _))) => {
            let [from, to] = if arc.ccw { [a, b] } else { [b, a] };
            segment_touches_arc(rim.ends[0], rim.ends[1], &Arc2 { center: arc.center, from, to })
        }
        (Some(arc), Some((other, _))) => {
            let [from, to] = if other.ccw { [a, b] } else { [b, a] };
            datum_math::arcs_touch(&arc, &Arc2 { center: other.center, from, to })
        }
    };
    if !touches {
        return Ok(None);
    }
    let contains = |s: Segment, p: Vec2| {
        let [a, b] = s.ends;
        match s.arc {
            Some((arc, _)) => {
                let angle = arc.turn(a, p).abs();
                angle > 0.0 && angle < arc.turn(a, b).abs() && angle < TAU
            }
            None => {
                let u = Vec2::new(b.x - a.x, b.y - a.y);
                let along = (p.x - a.x) * u.x + (p.y - a.y) * u.y;
                along > 0.0 && along < u.x * u.x + u.y * u.y
            }
        }
    };
    let near = rim.ends[usize::from(end)];
    let distance = |p: Vec2| (p.x - near.x).powi(2) + (p.y - near.y).powi(2);
    crossings(rim.carrier(), boundary.carrier())
        .into_iter()
        .filter(|&p| contains(rim, p) && contains(boundary, p))
        .min_by(|&a, &b| distance(a).total_cmp(&distance(b)))
        .map(Some)
        .ok_or_else(|| BrepError::Degenerate("unfold: the path flange touches its neighbouring edge at a degenerate joint".into()))
}

fn check_loop(segments: &[Segment]) -> Result<(), BrepError> {
    let rim = ProfileLoop {
        points: segments.iter().map(|s| s.ends[0]).collect(),
        arcs: segments.iter().map(|s| s.arc.map(|(a, _)| a)).collect(),
        vertices: Vec::new(),
        sides: Vec::new(),
    };
    if rim.touches_nonadjacent(0..segments.len(), |_, _| true) {
        return Err(BrepError::Degenerate("unfold: the path flange outline crosses itself".into()));
    }
    Ok(())
}

fn seg_param(s: Segment, p: Vec2) -> Option<f64> {
    let [a, b] = s.ends;
    if let Some((arc, radius)) = s.arc {
        if (libm::hypot(p.x - arc.center.x, p.y - arc.center.y) - radius).abs() > 1e-6 * radius.max(1.0) {
            return None;
        }
        let sweep = arc.turn(a, b);
        let da = Vec2::new(a.x - arc.center.x, a.y - arc.center.y);
        let dp = Vec2::new(p.x - arc.center.x, p.y - arc.center.y);
        let mut ang = libm::atan2(da.x * dp.y - da.y * dp.x, da.x * dp.x + da.y * dp.y);
        if arc.ccw {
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

fn seg_eval(s: Segment, t: f64) -> Vec2 {
    let [a, b] = s.ends;
    let Some((arc, _)) = s.arc else {
        return Vec2::new(a.x + (b.x - a.x) * t, a.y + (b.y - a.y) * t);
    };
    let turn = arc.turn(a, b);
    let dx = a.x - arc.center.x;
    let dy = a.y - arc.center.y;
    let (sn, cs) = libm::sincos(turn * t);
    Vec2::new(arc.center.x + dx * cs - dy * sn, arc.center.y + dx * sn + dy * cs)
}

fn segs_to_profile(segs: &[Segment]) -> ProfileLoop {
    ProfileLoop {
        points: segs.iter().map(|s| s.ends[0]).collect(),
        arcs: segs.iter().map(|s| s.arc.map(|(a, _)| a)).collect(),
        vertices: Vec::new(),
        sides: Vec::new(),
    }
}

fn split_seg_against(s: Segment, others: &[Segment]) -> Vec<Segment> {
    let mut ts = Vec::new();
    for &o in others {
        for pt in crossings(s.carrier(), o.carrier()) {
            if let (Some(t), Some(_)) = (seg_param(s, pt), seg_param(o, pt))
                && t > 1e-7
                && t < 1.0 - 1e-7
            {
                ts.push(t);
            }
        }
    }
    ts.sort_by(f64::total_cmp);
    ts.dedup_by(|a, b| (*a - *b).abs() < 1e-7);
    let mut pts = Vec::with_capacity(ts.len() + 2);
    pts.push(s.ends[0]);
    for t in ts {
        pts.push(seg_eval(s, t));
    }
    pts.push(s.ends[1]);
    pts.windows(2)
        .enumerate()
        .map(|(k, w)| {
            let id = if k == 0 { s.id } else { TopoId::derive("path_flange.flat_split").id(s.id).index(k as u64).finish() };
            Segment { id, ends: [w[0], w[1]], arc: s.arc }
        })
        .collect()
}

fn subtract_notch_from_outline(outline: &mut Vec<Segment>, cut: &[Segment]) -> bool {
    let touches = outline.iter().any(|&o| {
        cut.iter().any(|&c| crossings(o.carrier(), c.carrier()).into_iter().any(|p| seg_param(o, p).is_some() && seg_param(c, p).is_some()))
    });
    if !touches {
        return false;
    }
    let out_prof = segs_to_profile(outline);
    let cut_prof = segs_to_profile(cut);
    let oriented_cut: Vec<Segment> = if (out_prof.area() >= 0.0) == (cut_prof.area() >= 0.0) {
        cut.iter()
            .rev()
            .map(|&s| Segment { id: s.id, ends: [s.ends[1], s.ends[0]], arc: s.arc.map(|(a, r)| (ProfileArc { ccw: !a.ccw, ..a }, r)) })
            .collect()
    } else {
        cut.to_vec()
    };

    let mut pool = Vec::new();
    for &o in outline.iter() {
        for sub in split_seg_against(o, &oriented_cut) {
            if cut_prof.winding(seg_eval(sub, 0.5)) == 0 {
                pool.push(sub);
            }
        }
    }
    for &c in &oriented_cut {
        for sub in split_seg_against(c, outline) {
            if out_prof.winding(seg_eval(sub, 0.5)) != 0 {
                pool.push(sub);
            }
        }
    }
    if pool.is_empty() {
        return false;
    }
    let mut ordered = Vec::with_capacity(pool.len());
    let mut used = vec![false; pool.len()];
    ordered.push(pool[0]);
    used[0] = true;
    while ordered.len() < pool.len() {
        let Some(last) = ordered.last() else { break };
        let cur_end = last.ends[1];
        let next_ix = (0..pool.len()).filter(|&i| !used[i]).min_by(|&a, &b| {
            let da = libm::hypot(pool[a].ends[0].x - cur_end.x, pool[a].ends[0].y - cur_end.y);
            let db = libm::hypot(pool[b].ends[0].x - cur_end.x, pool[b].ends[0].y - cur_end.y);
            da.total_cmp(&db)
        });
        let Some(ix) = next_ix else { break };
        if libm::hypot(pool[ix].ends[0].x - cur_end.x, pool[ix].ends[0].y - cur_end.y) > 1e-4 {
            return false;
        }
        used[ix] = true;
        ordered.push(pool[ix]);
    }
    *outline = ordered;
    true
}
