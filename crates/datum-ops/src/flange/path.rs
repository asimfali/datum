//! A right-angle flange along a planar sheet boundary.

mod cut;
mod cyl_cut;
mod flat;
mod profile;

use std::collections::BTreeSet;
use std::f64::consts::FRAC_PI_2;
use std::sync::Arc as StdArc;

use datum_brep::{
    Arc, Body, BrepError, Cone, Curve, CurveSpec, Cylinder, FaceSpec, Ix, Plane, ProfileArc, ProfileLoop, Surface, TopoId, Torus, Vertex,
    build_with_curves,
};
use datum_math::{Vec2, Vec3};

use super::{flange_path, flange_profile, path_attachment, path_direction, unit};
use crate::Placed;
use crate::sketch::{nearly_parallel, within_rounding};

/// One segment along a cylindrical or bent-sheet rim path.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum RimSegKind {
    Line { p0: Vec3, tangent: Vec3, normal: Vec3, len: f64 },
    Arc { center: Vec3, r_sel: f64, r_in: f64, r_out: f64, rad_0: Vec3, tang_0: Vec3, sweep: f64, face_out_sign: f64 },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct RimSegment {
    pub(crate) sel_face: TopoId,
    pub(crate) opp_face: TopoId,
    pub(crate) kind: RimSegKind,
}

/// A mirrored path flange on the opposite rim (`y = 0`) of a [`RimBase`].
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct BottomFlange {
    pub(crate) feature: TopoId,
    pub(crate) path: Vec<TopoId>,
    pub(crate) spans: Vec<profile::ProfileSpan>,
}

/// A path flange on a cylindrical or bent-sheet rim and the geometry needed for its neutral blank.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RimBase {
    pub(crate) rim_origin: Vec3,
    pub(crate) rim_dir: Vec3,
    pub(crate) height: f64,
    pub(crate) segments: Vec<RimSegment>,
    pub(crate) bottom: Option<BottomFlange>,
}

impl RimBase {
    pub(crate) fn has_lines(&self) -> bool {
        self.segments.iter().any(|s| matches!(s.kind, RimSegKind::Line { .. }))
    }

    pub(crate) fn bottom_width(&self, k: f64) -> f64 {
        let Some(bot) = &self.bottom else {
            return 0.0;
        };
        bot.spans
            .iter()
            .map(|&span| match span {
                profile::ProfileSpan::Bend { r_top, r_bot, angle0, angle1, .. } => {
                    (angle1 - angle0).abs() * crate::unfold::neutral(r_top.min(r_bot), r_top.max(r_bot), k)
                }
                profile::ProfileSpan::Flat { len, .. } => len,
            })
            .sum()
    }

    pub(crate) fn start_p0(&self) -> Vec3 {
        match self.segments[0].kind {
            RimSegKind::Line { p0, .. } => p0,
            RimSegKind::Arc { center, r_sel, rad_0, .. } => center + rad_0 * r_sel,
        }
    }

    pub(crate) fn start_tangent(&self) -> Vec3 {
        match self.segments[0].kind {
            RimSegKind::Line { tangent, .. } => tangent,
            RimSegKind::Arc { tang_0, .. } => tang_0,
        }
    }

    pub(crate) fn end_p(&self) -> Vec3 {
        match self.segments[self.segments.len() - 1].kind {
            RimSegKind::Line { p0, tangent, len, .. } => p0 + tangent * len,
            RimSegKind::Arc { center, r_sel, rad_0, tang_0, sweep, .. } => {
                let (s, c) = libm::sincos(sweep);
                center + (rad_0 * c + tang_0 * s) * r_sel
            }
        }
    }

    pub(crate) fn end_tangent(&self) -> Vec3 {
        match self.segments[self.segments.len() - 1].kind {
            RimSegKind::Line { tangent, .. } => tangent,
            RimSegKind::Arc { rad_0, tang_0, sweep, .. } => {
                let (s, c) = libm::sincos(sweep);
                tang_0 * c - rad_0 * s
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct PathFlange {
    pub body: Body,
    base: StdArc<Body>,
    feature: TopoId,
    face: TopoId,
    opposite: Option<TopoId>,
    path: Vec<TopoId>,
    radius: f64,
    thickness: f64,
    height: f64,
    angle: f64,
    closed: bool,
    inner_is_selected: bool,
    straight: Vec<PanelFlange>,
    cuts: Vec<PathCut>,
    pub(crate) face_aliases: Vec<(TopoId, TopoId)>,
    pub(crate) profile_spans: Vec<profile::ProfileSpan>,
    pub(crate) u_start: f64,
    pub(crate) rim_base: Option<RimBase>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PathCut {
    pub(crate) feature: TopoId,
    pub(crate) k_factor: f64,
    pub(crate) loops: Vec<FlatCutLoop>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct FlatCutLoop {
    pub(crate) edges: Vec<FlatCutEdge>,
    pub(crate) touches_bend_or_wall: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct FlatCutEdge {
    pub(crate) ends: [Vec2; 2],
    pub(crate) arc: Option<(Vec2, bool)>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PanelFlange {
    pub(crate) feature: TopoId,
    pub(crate) key: TopoId,
    pub(crate) edge: TopoId,
    pub(crate) radius: f64,
    pub(crate) angle: f64,
    pub(crate) wall: f64,
    pub(crate) inner_is_selected: bool,
}

impl PathFlange {
    /// Ordinary flange targets along the remaining sides of the original flat panel.
    pub fn flange_loops(&self) -> Vec<super::FlangeLoop> {
        let planes = std::iter::once(self.face)
            .chain(self.opposite)
            .filter_map(|id| self.body.faces().binary_search_by_key(&id, |f| f.id).ok().map(|i| i as Ix))
            .collect();
        super::flange_loops_on(&self.body, &planes)
    }

    /// Keep the development of full-edge flanges added directly to the original panel.
    pub(crate) fn with_panel_flanges(&self, feature: TopoId, edges: &[String], dims: super::FlangeDims, result: Body) -> crate::Value {
        let mut added = self.straight.clone();
        if dims.width.is_edge() && dims.corner.is_open() && !dims.flush && dims.round.is_none() && dims.to.is_empty() && dims.to_face.is_none() {
            let support = self.body.faces().iter().position(|face| face.id == self.face);
            if let Some(support) = support {
                let boundary: BTreeSet<_> = self
                    .body
                    .face_loops(support as Ix)
                    .flat_map(|l| self.body.loop_half_edges(l))
                    .map(|h| self.body.edges()[self.body.half_edges()[h as usize].edge as usize].id)
                    .collect();
                let chosen_normal = crate::sketch::face_plane(&self.body, &format!("{:?}", self.face)).ok().map(|p| p.normal);
                let describe = |name: &str| {
                    let id = TopoId::parse(name)?;
                    let base = super::base(&self.body, id, dims.flip, &BTreeSet::new()).ok()?;
                    let edge_id = |[a, b]: [Ix; 2]| TopoId::edge(self.body.vertices()[a as usize].id, self.body.vertices()[b as usize].id);
                    let edge = [base.inner, base.outer].map(edge_id).into_iter().find(|e| boundary.contains(e) && !self.path.contains(e))?;
                    let shape = super::Shape::of(&self.body, &base, dims).ok()?;
                    let inner_is_selected = chosen_normal.is_some_and(|n| base.up.dot(n) > 0.0);
                    Some(PanelFlange {
                        feature,
                        key: base.key,
                        edge,
                        radius: shape.radius,
                        angle: dims.angle.to_radians(),
                        wall: shape.wall,
                        inner_is_selected,
                    })
                };
                if let Some(records) = edges.iter().map(|e| describe(e)).collect::<Option<Vec<_>>>() {
                    for record in records {
                        if !added.iter().any(|f| f.edge == record.edge) {
                            added.push(record);
                        }
                    }
                    return crate::Value::PathFlange(Box::new(self.with_body(result, added)));
                }
            }
        }
        crate::Value::Body(result)
    }

    fn with_body(&self, body: Body, straight: Vec<PanelFlange>) -> Self {
        Self {
            body,
            base: StdArc::clone(&self.base),
            feature: self.feature,
            face: self.face,
            opposite: self.opposite,
            path: self.path.clone(),
            radius: self.radius,
            thickness: self.thickness,
            height: self.height,
            angle: self.angle,
            closed: self.closed,
            inner_is_selected: self.inner_is_selected,
            straight,
            cuts: self.cuts.clone(),
            face_aliases: self.face_aliases.clone(),
            profile_spans: self.profile_spans.clone(),
            u_start: self.u_start,
            rim_base: self.rim_base.clone(),
        }
    }

    pub(crate) fn cut_panel(&self, feature: TopoId, sketch: &Placed) -> Result<Self, BrepError> {
        cut::cut_path_flange(self, feature, sketch)
    }

    pub(crate) fn cut_lines(
        &self,
        feature: TopoId,
        sketch: &Placed,
        closed: Option<&Placed>,
        chains: &[(String, Vec<crate::sketch::ChainPiece>)],
        kerf: f64,
    ) -> Result<Self, BrepError> {
        cut::cut_path_flange_with_lines(self, feature, sketch, closed, chains, kerf)
    }
}

/// Mirror a bent-sheet or cylindrical rim [`PathFlange`] onto the opposite rim of the same sheet.
pub(crate) fn mirror_rim_flange(
    feature: TopoId,
    values: &[&crate::Value],
    original: &PathFlange,
    plane: Option<crate::sketch::SketchPlane>,
) -> Result<PathFlange, BrepError> {
    if values.len() > 3 {
        return Err(BrepError::Unsupported("mirroring a path flange together with cuts is not supported yet".into()));
    }
    let target_body = values[0].body().ok_or_else(|| BrepError::Sketch("a flange mirror takes sheet bodies".into()))?;
    let attachment = values[1].body().ok_or_else(|| BrepError::Sketch("a flange mirror takes sheet bodies".into()))?;
    let rim = original.rim_base.as_ref().ok_or_else(|| BrepError::Unsupported("mirroring this path flange is not supported".into()))?;
    if rim.bottom.is_some() {
        return Err(BrepError::Unsupported("this path flange is already mirrored on both rims".into()));
    }

    let plane = if let Some(p) = plane {
        if !nearly_parallel(p.normal, rim.rim_dir) {
            return Err(BrepError::Sketch("no sheet edge coincides with the reflected attachment".into()));
        }
        p
    } else {
        crate::sketch::SketchPlane { origin: rim.rim_origin - rim.rim_dir * (0.5 * rim.height), x_axis: rim.start_tangent(), normal: rim.rim_dir }
    };
    let reflect_dir = |v: Vec3| v - plane.normal * (2.0 * v.dot(plane.normal) / plane.normal.dot(plane.normal));
    let reflect = |v: Vec3| plane.origin + reflect_dir(v - plane.origin);

    // Verify that the reflected rim lies on the opposite sheet rim (`rim_origin - rim_dir * height`).
    let reflected_origin = reflect(rim.rim_origin);
    let expected_origin = rim.rim_origin - rim.rim_dir * rim.height;
    let rim_err = (reflected_origin - expected_origin).dot(rim.rim_dir).abs();
    if rim_err > 1e-3 {
        return Err(BrepError::Sketch("no sheet edge coincides with the reflected attachment".into()));
    }

    let half_a = |h: Ix| attachment.half_edges()[h as usize];
    let half_t = |h: Ix| target_body.half_edges()[h as usize];
    let close_pt = |a: Vec3, b: Vec3| {
        let d = a - b;
        d.dot(d) < 1e-6
    };
    let mut reflected_in_seg_order = Vec::with_capacity(original.path.len());
    for &eid in &original.path {
        let e_ix =
            attachment.edges().binary_search_by_key(&eid, |e| e.id).map_err(|_| BrepError::LostReference(format!("flange path edge `{eid:?}`")))?;
        let e = &attachment.edges()[e_ix];
        let pa = attachment.point(half_a(e.half).origin);
        let pb = attachment.point(half_a(attachment.next(e.half)).origin);
        let (ra, rb) = (reflect(pa), reflect(pb));
        let mut found = target_body.edges().iter().filter(|te| {
            let ta = target_body.point(half_t(te.half).origin);
            let tb = target_body.point(half_t(target_body.next(te.half)).origin);
            (close_pt(ta, ra) && close_pt(tb, rb)) || (close_pt(ta, rb) && close_pt(tb, ra))
        });
        let Some(te) = found.next() else {
            return Err(BrepError::Sketch("no sheet edge coincides with the reflected attachment".into()));
        };
        if found.next().is_some() {
            return Err(BrepError::Sketch("several sheet edges coincide with the reflected attachment".into()));
        }
        reflected_in_seg_order.push(te.id);
    }

    let base_pf = match values[0] {
        crate::Value::PathFlange(pf) if pf.rim_base.is_some() => pf.as_ref(),
        _ => original,
    };
    let mut alias_to_orig = std::collections::BTreeMap::new();
    for &(alias, orig) in &base_pf.face_aliases {
        alias_to_orig.insert(alias, orig);
    }
    let face_of_t = |h: Ix| target_body.loops()[half_t(h).loop_ix as usize].face;
    let orig_face_id = |f_ix: Ix| {
        let fid = target_body.faces()[f_ix as usize].id;
        alias_to_orig.get(&fid).copied().unwrap_or(fid)
    };

    // Orient the reflected half-edges on `target_body` directly from `rim.segments` (without
    // running `unfold::side_faces` on a body that already carries torus/cone path-flange faces).
    let mut reflected_hes = Vec::with_capacity(reflected_in_seg_order.len());
    for (i, &eid) in reflected_in_seg_order.iter().enumerate() {
        let e_ix = target_body
            .edges()
            .binary_search_by_key(&eid, |e| e.id)
            .map_err(|_| BrepError::LostReference(format!("reflected flange path edge `{eid:?}`")))?;
        let e = &target_body.edges()[e_ix];
        let [a, b] = [e.half, half_t(e.half).twin];
        let want = rim.segments[i].sel_face;
        let h = if orig_face_id(face_of_t(a)) == want {
            a
        } else if orig_face_id(face_of_t(b)) == want {
            b
        } else {
            return Err(BrepError::Sketch("no sheet edge coincides with the reflected attachment".into()));
        };
        reflected_hes.push(h);
    }
    if reflected_hes.len() >= 2 && half_t(target_body.next(reflected_hes[0])).origin != half_t(reflected_hes[1]).origin {
        reflected_hes.reverse();
    }
    let reflected_first_face = target_body.faces()[face_of_t(reflected_hes[0]) as usize].id;
    let reflected_path = super::FlangePath { face: reflected_first_face, half_edges: reflected_hes, closed: original.closed };
    let path_faces: BTreeSet<Ix> = reflected_path.half_edges.iter().map(|&h| face_of_t(h)).collect();
    let built_pf = if path_faces.len() > 1 {
        profile::build_bent_rim_flange_core(feature, target_body, &reflected_path, Some(&original.profile_spans), None, 0.0, original.radius, false)?
    } else {
        let f_ix = target_body
            .faces()
            .binary_search_by_key(&reflected_path.face, |f| f.id)
            .map_err(|_| BrepError::LostReference("flange path face".into()))?;
        let Surface::Cylinder(cyl) = target_body.faces()[f_ix].surface else {
            return Err(BrepError::Unsupported("mirroring this path flange is not supported".into()));
        };
        profile::build_cylinder_rim_flange_core(
            feature,
            target_body,
            &reflected_path,
            cyl,
            Some(&original.profile_spans),
            None,
            0.0,
            original.radius,
            false,
        )?
    };

    // Merge into the target's `PathFlange` metadata so unfold and bidirectional cuts cover both rims.
    let mut new_rim = base_pf.rim_base.clone().unwrap_or_else(|| rim.clone());
    new_rim.bottom = Some(BottomFlange { feature, path: reflected_in_seg_order, spans: original.profile_spans.clone() });

    // Shift any pre-existing cuts upward by the new bottom flange's width so their blank coordinates stay aligned.
    let mut shifted_cuts = base_pf.cuts.clone();
    for cut in &mut shifted_cuts {
        let dy = new_rim.bottom_width(cut.k_factor);
        for lp in &mut cut.loops {
            for e in &mut lp.edges {
                e.ends[0].y += dy;
                e.ends[1].y += dy;
                if let Some((c, _)) = &mut e.arc {
                    c.y += dy;
                }
            }
        }
    }

    let mut out = base_pf.with_body(built_pf.body, base_pf.straight.clone());
    out.cuts = shifted_cuts;
    out.rim_base = Some(new_rim);
    Ok(out)
}

struct Station {
    base: Vec3,
    outward: Vec3,
    tangent: Vec3,
    ids: [TopoId; 6],
}

fn arc(from: TopoId, to: TopoId, center: Vec3, axis: Vec3, radius: f64) -> CurveSpec {
    CurveSpec { from, to, curve: Curve::Arc(Arc { center, axis, radius }) }
}

pub(crate) fn flanges_on_path(
    feature: TopoId,
    body: &Body,
    ids: &[TopoId],
    profile: Option<&Placed>,
    height: f64,
    radius: f64,
    flip: bool,
) -> Result<PathFlange, BrepError> {
    let path = flange_path(body, ids)?;
    let path_faces: BTreeSet<Ix> = path.half_edges.iter().map(|&h| body.loops()[body.half_edges()[h as usize].loop_ix as usize].face).collect();
    if path_faces.len() > 1 {
        return profile::build_bent_rim_flange(feature, body, &path, profile, height, radius, flip);
    }
    let face = body.faces().binary_search_by_key(&path.face, |f| f.id).map_err(|_| BrepError::LostReference("flange path face".into()))?;
    if let Surface::Cylinder(cyl) = body.faces()[face].surface {
        return profile::build_cylinder_rim_flange(feature, body, &path, cyl, profile, height, radius, flip);
    }
    let normal = unit(body.faces()[face].surface.plane().ok_or_else(|| BrepError::Degenerate("flange path needs a planar sheet".into()))?.normal);
    let (height, angle, towards_face) = if let Some(profile) = profile {
        let points = flange_profile(body, &path, profile)?;
        if points.len() > 2 {
            return profile::build_multi_span_flange(feature, body, &path, profile, &points, radius, flip);
        }
        let [from, to] = points.as_slice() else {
            return Err(BrepError::Unsupported("a path flange currently needs a one-segment profile".into()));
        };
        let direction = *to - *from;
        let len = direction.dot(direction).sqrt();
        let (attach_h, attach_end) = path_attachment(body, &path, *from, profile.frame[3])
            .ok_or_else(|| BrepError::Sketch("the flange profile must start on the path and lie across it".into()))?;
        let attach_tangent = unit(path_direction(body, attach_h, attach_end));
        let attach_outward = attach_tangent.cross(normal);
        let u = direction.dot(attach_outward);
        let v = direction.dot(normal);
        if within_rounding(v.abs(), len) {
            return Err(BrepError::Degenerate("a path flange profile cannot lie in the sheet plane".into()));
        }
        let mut angle = libm::atan2(v.abs(), u);
        if within_rounding((angle - FRAC_PI_2).abs(), 1.0) {
            angle = FRAC_PI_2;
        }
        (len, angle, v > 0.0)
    } else {
        (height, FRAC_PI_2, true)
    };
    if !(height.is_finite() && height > 0.0 && radius.is_finite() && radius > 0.0) {
        return Err(BrepError::Degenerate("a path flange needs a positive radius and straight length".into()));
    }
    let inner_is_selected = towards_face != flip;
    let up = if inner_is_selected { normal } else { -normal };
    let half = |h: Ix| body.half_edges()[h as usize];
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
    if thickness <= 0.0 {
        return Err(BrepError::Degenerate("the flange path has no sheet thickness".into()));
    }
    let role = |tag, source, index| TopoId::derive(tag).id(feature).id(source).index(index).finish();
    let mut vertices = body.vertices().to_vec();
    let mut curves = body.curve_specs();
    let mut stations = Vec::with_capacity(pairs.len());
    let (s, c) = if within_rounding((angle - FRAC_PI_2).abs(), 1.0) { (1.0, 0.0) } else { libm::sincos(angle) };
    let right_angle = c == 0.0;
    let far = radius + thickness;
    let offsets = [0.0, radius * s, radius * s + height * c, far * s + height * c, far * s, 0.0];
    let heights = [0.0, radius * (1.0 - c), radius * (1.0 - c) + height * s, radius - far * c + height * s, radius - far * c, -thickness];
    for (i, [chosen, other]) in pairs.into_iter().enumerate() {
        let a = body.point(chosen);
        let b = body.point(other);
        let error = a - b - normal * thickness;
        let size = a.to_array().into_iter().chain(b.to_array()).map(f64::abs).fold(thickness, f64::max);
        if !within_rounding(error.dot(error).sqrt(), size) {
            return Err(BrepError::Unsupported("path flange needs constant thickness across its entire boundary".into()));
        }
        // At a tangent joint, a curved edge gives the direction analytically.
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
        let (inner, outer) = if inner_is_selected { (chosen, other) } else { (other, chosen) };
        let base = body.point(inner);
        let root = body.vertices()[chosen as usize].id;
        let ids = std::array::from_fn(|k| match k {
            0 => body.vertices()[inner as usize].id,
            5 => body.vertices()[outer as usize].id,
            _ => role("path_flange.vertex", root, k as u64),
        });
        for k in 1..5 {
            vertices.push(Vertex { id: ids[k], point: base + outward * offsets[k] + up * heights[k] });
        }
        let center = base + up * radius;
        let axis = outward.cross(up);
        curves.extend([arc(ids[0], ids[1], center, axis, radius), arc(ids[5], ids[4], center, axis, far)]);
        stations.push(Station { base, outward, tangent, ids });
    }

    let mut faces: Vec<_> = (0..body.faces().len() as Ix).filter(|f| !gone.contains(f)).map(|f| body.face_spec(f)).collect();
    let orient = |mut ids: Vec<_>| {
        if !inner_is_selected {
            ids.reverse();
        }
        ids
    };
    for i in 0..path.half_edges.len() {
        let a = &stations[i];
        let b = &stations[(i + 1) % stations.len()];
        let h = path.half_edges[i];
        let edge = &body.edges()[half(h).edge as usize];
        let tangent = unit(path_direction(body, h, false));
        let section_center = a.base + up * radius;
        let (bends, walls, tip) = if let Some(turn) = body.edge_arc(edge) {
            let axis = if h == edge.half { turn.axis } else { -turn.axis };
            let center = |z| turn.center + up * ((a.base - turn.center).dot(up) + z);
            let radial = unit(body.point(origin(h)) - turn.center);
            let sense = if a.outward.dot(radial) > 0.0 { 1.0 } else { -1.0 };
            let at = |o| turn.radius + sense * o;
            if offsets[1..5].iter().any(|&o| at(o) <= 0.0) || (angle > FRAC_PI_2 && at(far) <= 0.0) {
                return Err(BrepError::Degenerate("path flange crosses the axis of a turn".into()));
            }
            for k in 1..5 {
                curves.push(arc(a.ids[k], b.ids[k], center(heights[k]), axis, at(offsets[k])));
            }
            let bends = [false, true].map(|outer| {
                Surface::Torus(Torus {
                    center: center(radius),
                    axis: normal,
                    major: turn.radius,
                    minor: if outer { far } else { radius },
                    convex: outer,
                })
            });
            let (walls, tip) = if right_angle {
                (
                    [false, true].map(|outer| {
                        Surface::Cylinder(Cylinder {
                            origin: center(radius),
                            axis: normal,
                            radius: at(if outer { far } else { radius }),
                            convex: outer == (sense > 0.0),
                        })
                    }),
                    Surface::Plane(Plane { origin: a.base + up * heights[2], normal: up }),
                )
            } else {
                (
                    [false, true].map(|outer| {
                        let k = if outer { 4 } else { 1 };
                        Surface::Cone(Cone {
                            origin: center(heights[k]),
                            axis: up,
                            radius: at(offsets[k]),
                            slope: sense * c / s,
                            convex: outer == (sense > 0.0),
                        })
                    }),
                    Surface::Cone(Cone {
                        origin: center(heights[2]),
                        axis: up,
                        radius: at(offsets[2]),
                        slope: -sense * s / c,
                        convex: (c * sense) > 0.0,
                    }),
                )
            };
            (bends, walls, tip)
        } else {
            let (walls, tip) = if right_angle {
                (
                    [-1.0, 1.0].map(|sign| {
                        let d = if sign > 0.0 { far } else { radius };
                        Surface::Plane(Plane { origin: a.base + a.outward * d, normal: a.outward * sign })
                    }),
                    Surface::Plane(Plane { origin: a.base + up * heights[2], normal: up }),
                )
            } else {
                (
                    [
                        Surface::Plane(Plane { origin: a.base + a.outward * offsets[1] + up * heights[1], normal: -a.outward * s + up * c }),
                        Surface::Plane(Plane { origin: a.base + a.outward * offsets[4] + up * heights[4], normal: a.outward * s - up * c }),
                    ],
                    Surface::Plane(Plane { origin: a.base + a.outward * offsets[2] + up * heights[2], normal: a.outward * c + up * s }),
                )
            };
            (
                [false, true].map(|outer| {
                    Surface::Cylinder(Cylinder { origin: section_center, axis: tangent, radius: if outer { far } else { radius }, convex: outer })
                }),
                walls,
                tip,
            )
        };
        for (k, surface) in [bends[0], walls[0], tip, walls[1], bends[1]].into_iter().enumerate() {
            faces.push(FaceSpec {
                id: role("path_flange.face", edge.id, k as u64),
                surface,
                loops: vec![orient(vec![a.ids[k], a.ids[k + 1], b.ids[k + 1], b.ids[k]])],
            });
        }
    }
    let max_outward = offsets[1..5].iter().copied().fold(0.0_f64, f64::max);
    if max_outward > 0.0 {
        check_footprint(body, &path.half_edges, &stations, normal, max_outward, path.closed)?;
    }
    if !path.closed {
        let [first, last] = [0, stations.len() - 1].map(|i| &stations[i]);
        for (station, end) in [(first, false), (last, true)] {
            let mut ids = station.ids.to_vec();
            if !end {
                ids.reverse();
            }
            faces.push(FaceSpec {
                id: role("path_flange.cap", station.ids[0], u64::from(end)),
                surface: Surface::Plane(Plane { origin: station.base, normal: if end { station.tangent } else { -station.tangent } }),
                loops: vec![orient(ids)],
            });
        }
    }
    let edges = path.half_edges.iter().map(|&h| body.edges()[half(h).edge as usize].id).collect();
    let built = build_with_curves(vertices, faces, curves)?;
    Ok(PathFlange {
        base: StdArc::new(built.clone()),
        body: built,
        feature,
        face: path.face,
        opposite: (across_sheet.len() == 1).then(|| across_sheet.first().copied()).flatten(),
        path: edges,
        radius,
        thickness,
        height,
        angle,
        closed: path.closed,
        inner_is_selected,
        straight: Vec::new(),
        cuts: Vec::new(),
        face_aliases: Vec::new(),
        profile_spans: Vec::new(),
        u_start: 0.0,
        rim_base: None,
    })
}

// Check the projected rim against itself and the rest of its sheet boundary.
// The two terminating neighbours may overlap the projection of a bend at an oblique end;
// their local relief is a separate geometric operation.
fn check_footprint(body: &Body, path: &[Ix], stations: &[Station], normal: Vec3, width: f64, closed: bool) -> Result<(), BrepError> {
    let [first, last] = [path[0], path[path.len() - 1]];
    let half = |h: Ix| body.half_edges()[h as usize];
    let origin = body.point(half(first).origin);
    let x = stations[0].tangent;
    let y = normal.cross(x);
    let project = |p: Vec3| {
        let d = p - origin;
        Vec2::new(d.dot(x), d.dot(y))
    };
    let profile_arc = |h| {
        let e = &body.edges()[half(h).edge as usize];
        body.edge_arc(e).map(|arc| ProfileArc { center: project(arc.center), ccw: (arc.axis.dot(normal) > 0.0) == (h == e.half) })
    };
    if closed {
        let points: Vec<_> = stations.iter().map(|s| project(s.base + s.outward * width)).collect();
        let arcs: Vec<_> = path.iter().map(|&h| profile_arc(h)).collect();
        let new_edges = arcs.len();
        let footprint = ProfileLoop { points, arcs, vertices: Vec::new(), sides: Vec::new() };
        if footprint.touches_nonadjacent(0..new_edges, |_, _| false) {
            return Err(BrepError::Degenerate("the path flange crosses the sheet boundary or itself".into()));
        }
        return Ok(());
    }
    let rim = stations.iter().map(|s| project(s.base + s.outward * width));
    let mut points = vec![Vec2::new(0.0, 0.0)];
    points.extend(rim);
    let mut arcs = vec![None];
    arcs.extend(path.iter().map(|&h| profile_arc(h)));
    arcs.push(None);
    let new_edges = arcs.len();
    let mut h = body.next(last);
    while h != first {
        points.push(project(body.point(half(h).origin)));
        arcs.push(profile_arc(h));
        h = body.next(h);
    }
    let footprint = ProfileLoop { points, arcs, vertices: Vec::new(), sides: Vec::new() };
    let before_start = footprint.points.len() - 1;
    if footprint.touches_nonadjacent(0..new_edges, |i, j| !(j == new_edges && i >= new_edges - 2 || j == before_start && i <= 1)) {
        return Err(BrepError::Degenerate("the path flange crosses the sheet boundary or itself".into()));
    }
    Ok(())
}
