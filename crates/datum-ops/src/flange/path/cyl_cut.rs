//! Through-thickness cuts on a cylindrical rim [`PathFlange`].

use std::collections::{BTreeMap, BTreeSet};
use std::f64::consts::PI;

use datum_brep::{Bicubic, BrepError, Cubic, Curve, CurveSpec, FaceSpec, Ix, ProfileArc, ProfileLoop, Surface, TopoId, Vertex, build_with_curves};
use datum_math::{Vec2, Vec3, crossings};

use super::cut::{
    arc_sweep, carrier_of, edge_param, edges_touch, eval_edge, eval_span_uv, loop_to_profile, reverse_edges, split_edge_at, trace_cycles,
};
use super::profile::ProfileSpan;
use super::{FlatCutEdge, FlatCutLoop, PathCut, PathFlange, RimBase, RimSegKind};
use crate::Placed;
use crate::sketch::{ChainPiece, nearly_parallel, profile_loops};
use crate::unfold::neutral;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum CylRegion {
    Panel(usize, usize), // (station_ix, band_ix: 0..sheet_band = bottom flange, sheet_band = sheet body, >sheet_band = top flange)
    BottomRim(usize),
    TopTip(usize),
    BottomCap(usize), // 0 = start bottom flange cap, 1 = end bottom flange cap
    GapCap(usize),    // 0 = start gap face, 1 = end gap face (sheet body)
    EndCap(usize),    // 0 = start top flange cap, 1 = end top flange cap
    CutWall,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum CylSeam {
    BottomRim(usize),
    Horizontal(usize, usize), // (station_ix, boundary_ix 1..=m)
    TopTip(usize),
    Station(usize, usize), // (station_ix, band_ix 0..=m)
    EndCap(usize, usize),  // (0 = x=0, 1 = x=circ_len, band_ix 0..=m)
}

struct CylLayout {
    circ_len: f64,
    x_bounds: Vec<f64>,
    y_bounds: Vec<f64>,
    r_neutrals: Vec<f64>,
    sheet_band: usize,
    y_sheet_0: f64,
}

impl CylLayout {
    fn new(flange: &PathFlange, rim: &RimBase, k: f64) -> Result<Self, BrepError> {
        let n_edges = rim.segments.len();
        let mut x_bounds = Vec::with_capacity(n_edges + 1);
        let mut r_neutrals = Vec::with_capacity(n_edges);
        x_bounds.push(0.0);
        let mut acc = 0.0;
        for seg in &rim.segments {
            match seg.kind {
                RimSegKind::Line { len, .. } => {
                    r_neutrals.push(0.0);
                    acc += len;
                }
                RimSegKind::Arc { r_in, r_out, sweep, .. } => {
                    let r_n = neutral(r_in, r_out, k);
                    r_neutrals.push(r_n);
                    acc += r_n * sweep;
                }
            }
            x_bounds.push(acc);
        }

        let sheet_band = rim.bottom.as_ref().map_or(0, |b| b.spans.len());
        let mut y_bounds = Vec::with_capacity(sheet_band + flange.profile_spans.len() + 2);
        y_bounds.push(0.0);
        let mut y_sheet_0 = 0.0;
        if let Some(bot) = &rim.bottom {
            for &span in bot.spans.iter().rev() {
                y_sheet_0 += match span {
                    ProfileSpan::Bend { r_top, r_bot, angle0, angle1, .. } => {
                        (angle1 - angle0).abs() * neutral(r_top.min(r_bot), r_top.max(r_bot), k)
                    }
                    ProfileSpan::Flat { len, .. } => len,
                };
                y_bounds.push(y_sheet_0);
            }
        }
        let mut y_cur = y_sheet_0 + rim.height;
        y_bounds.push(y_cur);
        for &span in &flange.profile_spans {
            y_cur += match span {
                ProfileSpan::Bend { r_top, r_bot, angle0, angle1, .. } => (angle1 - angle0).abs() * neutral(r_top.min(r_bot), r_top.max(r_bot), k),
                ProfileSpan::Flat { len, .. } => len,
            };
            y_bounds.push(y_cur);
        }

        Ok(Self { circ_len: acc, x_bounds, y_bounds, r_neutrals, sheet_band, y_sheet_0 })
    }

    fn total_h(&self) -> f64 {
        *self.y_bounds.last().unwrap_or(&0.0)
    }

    fn n_bands(&self) -> usize {
        self.y_bounds.len() - 1
    }

    fn span_for_band(&self, flange: &PathFlange, rim: &RimBase, band: usize) -> Option<ProfileSpan> {
        if band < self.sheet_band {
            rim.bottom.as_ref().map(|b| b.spans[self.sheet_band - 1 - band])
        } else if band > self.sheet_band {
            Some(flange.profile_spans[band - self.sheet_band - 1])
        } else {
            None
        }
    }

    fn classify(&self, pt: Vec2) -> (usize, usize) {
        let mut i = 0;
        while i + 2 < self.x_bounds.len() && pt.x > self.x_bounds[i + 1] {
            i += 1;
        }
        let mut b = 0;
        while b + 2 < self.y_bounds.len() && pt.y > self.y_bounds[b + 1] {
            b += 1;
        }
        (i, b)
    }

    fn eval_3d(&self, flange: &PathFlange, rim: &RimBase, seg_ix: usize, band: usize, pt: Vec2, is_top: bool) -> (Vec3, Vec3, Vec3) {
        let (u, v, du_dy, dv_dy) = if band == self.sheet_band {
            ((pt.y - self.y_sheet_0) - rim.height, if is_top { 0.0 } else { -flange.thickness }, 1.0, 0.0)
        } else if band < self.sheet_band
            && let Some(bot) = &rim.bottom
        {
            let span = bot.spans[self.sheet_band - 1 - band];
            let (y0, y1) = (self.y_bounds[band], self.y_bounds[band + 1]);
            let y_rev = y0 + y1 - pt.y;
            let (u_s, v_s, du_s, dv_s) = eval_span_uv(span, y_rev, y0, y1, is_top);
            (-rim.height - u_s, v_s, du_s, -dv_s)
        } else {
            eval_span_uv(flange.profile_spans[band - self.sheet_band - 1], pt.y, self.y_bounds[band], self.y_bounds[band + 1], is_top)
        };
        let dx_local = pt.x - self.x_bounds[seg_ix];
        match rim.segments[seg_ix].kind {
            RimSegKind::Line { p0, tangent, normal, .. } => {
                let pos = p0 + tangent * dx_local + rim.rim_dir * u + normal * v;
                let dp_dx = tangent;
                let dp_dy = rim.rim_dir * du_dy + normal * dv_dy;
                (pos, dp_dx, dp_dy)
            }
            RimSegKind::Arc { center, r_sel, rad_0, tang_0, face_out_sign, .. } => {
                let r_n = self.r_neutrals[seg_ix];
                let theta = dx_local / r_n;
                let (st, ct) = libm::sincos(theta);
                let rad = rad_0 * ct + tang_0 * st;
                let d_rad_dx = (tang_0 * ct - rad_0 * st) * (1.0 / r_n);
                let r = r_sel + face_out_sign * v;
                let pos = center + rim.rim_dir * u + rad * r;
                let dp_dx = d_rad_dx * r;
                let dp_dy = rim.rim_dir * du_dy + rad * (face_out_sign * dv_dy);
                (pos, dp_dx, dp_dy)
            }
        }
    }

    fn to_param(&self, flange: &PathFlange, rim: &RimBase, seg_ix: usize, band: usize, is_top: bool, p3: Vec3) -> Vec2 {
        let (x, u, v) = match rim.segments[seg_ix].kind {
            RimSegKind::Line { p0, tangent, normal, .. } => {
                let dp = p3 - p0;
                (self.x_bounds[seg_ix] + dp.dot(tangent), dp.dot(rim.rim_dir), dp.dot(normal))
            }
            RimSegKind::Arc { center, r_sel, rad_0, face_out_sign, sweep, .. } => {
                let circ_axis = -rim.rim_dir * face_out_sign;
                let dp = p3 - center;
                let u = dp.dot(rim.rim_dir);
                let radial = dp - rim.rim_dir * u;
                let rad_len = radial.dot(radial).sqrt();
                let rad = radial * (1.0 / rad_len.max(1e-12));
                let mut theta = libm::atan2(rad_0.cross(rad).dot(circ_axis), rad_0.dot(rad));
                if theta < -1e-7 && sweep > PI {
                    theta += 2.0 * PI;
                }
                let x = self.x_bounds[seg_ix] + theta * self.r_neutrals[seg_ix];
                let v = (rad_len - r_sel) * face_out_sign;
                (x, u, v)
            }
        };
        let span_t = |span: ProfileSpan, u_val: f64, v_val: f64| -> f64 {
            match span {
                ProfileSpan::Flat { top, bot, .. } => {
                    let [p0, p1] = if is_top { top } else { bot };
                    let du = p1.x - p0.x;
                    let dv = p1.y - p0.y;
                    let len2 = du * du + dv * dv;
                    if len2 > 1e-12 { ((u_val - p0.x) * du + (v_val - p0.y) * dv) / len2 } else { 0.0 }
                }
                ProfileSpan::Bend { center, angle0, angle1, .. } => {
                    let up = angle1 > angle0;
                    let phi = if up { libm::atan2(u_val - center.x, center.y - v_val) } else { libm::atan2(center.x - u_val, v_val - center.y) };
                    (phi - angle0) / (angle1 - angle0)
                }
            }
        };
        let y = if band == self.sheet_band {
            self.y_sheet_0 + rim.height + u
        } else if band < self.sheet_band
            && let Some(bot) = &rim.bottom
        {
            let (y0, y1) = (self.y_bounds[band], self.y_bounds[band + 1]);
            let span = bot.spans[self.sheet_band - 1 - band];
            let t = span_t(span, -rim.height - u, v);
            y1 - t * (y1 - y0)
        } else {
            let (y0, y1) = (self.y_bounds[band], self.y_bounds[band + 1]);
            let span = flange.profile_spans[band - self.sheet_band - 1];
            let t = span_t(span, u, v);
            y0 + t * (y1 - y0)
        };
        Vec2::new(x, y)
    }
}

fn build_cyl_seams(flange: &PathFlange, layout: &CylLayout) -> Vec<(CylSeam, FlatCutEdge)> {
    let n_edges = layout.x_bounds.len() - 1;
    let n_bands = layout.y_bounds.len() - 1;
    let mut seams = Vec::new();
    for i in 0..n_edges {
        let (x0, x1) = (layout.x_bounds[i], layout.x_bounds[i + 1]);
        seams.push((CylSeam::BottomRim(i), FlatCutEdge { ends: [Vec2::new(x0, 0.0), Vec2::new(x1, 0.0)], arc: None }));
        for (b, &y) in layout.y_bounds.iter().enumerate().take(n_bands).skip(1) {
            seams.push((CylSeam::Horizontal(i, b), FlatCutEdge { ends: [Vec2::new(x0, y), Vec2::new(x1, y)], arc: None }));
        }
        let yh = layout.total_h();
        seams.push((CylSeam::TopTip(i), FlatCutEdge { ends: [Vec2::new(x0, yh), Vec2::new(x1, yh)], arc: None }));
    }
    if !flange.closed {
        for b in 0..n_bands {
            let (y0, y1) = (layout.y_bounds[b], layout.y_bounds[b + 1]);
            seams.push((CylSeam::EndCap(0, b), FlatCutEdge { ends: [Vec2::new(0.0, y0), Vec2::new(0.0, y1)], arc: None }));
            seams.push((CylSeam::EndCap(1, b), FlatCutEdge { ends: [Vec2::new(layout.circ_len, y0), Vec2::new(layout.circ_len, y1)], arc: None }));
        }
    }
    let st_start = if flange.closed { 0 } else { 1 };
    for (i, &x) in layout.x_bounds.iter().enumerate().take(n_edges).skip(st_start) {
        for b in 0..n_bands {
            let (y0, y1) = (layout.y_bounds[b], layout.y_bounds[b + 1]);
            seams.push((CylSeam::Station(i, b), FlatCutEdge { ends: [Vec2::new(x, y0), Vec2::new(x, y1)], arc: None }));
        }
    }
    seams
}

fn seam_param_3d(flange: &PathFlange, rim: &RimBase, layout: &CylLayout, seam_id: CylSeam, is_top: bool, p3: Vec3) -> f64 {
    let n_edges = rim.segments.len();
    match seam_id {
        CylSeam::BottomRim(i) => {
            let (x0, x1) = (layout.x_bounds[i], layout.x_bounds[i + 1]);
            let x = layout.to_param(flange, rim, i, 0, is_top, p3).x;
            ((x - x0) / (x1 - x0)).clamp(0.0, 1.0)
        }
        CylSeam::Horizontal(i, b) => {
            let (x0, x1) = (layout.x_bounds[i], layout.x_bounds[i + 1]);
            let x = layout.to_param(flange, rim, i, b, is_top, p3).x;
            ((x - x0) / (x1 - x0)).clamp(0.0, 1.0)
        }
        CylSeam::TopTip(i) => {
            let (x0, x1) = (layout.x_bounds[i], layout.x_bounds[i + 1]);
            let x = layout.to_param(flange, rim, i, layout.n_bands() - 1, is_top, p3).x;
            ((x - x0) / (x1 - x0)).clamp(0.0, 1.0)
        }
        CylSeam::Station(i, b) => {
            let (y0, y1) = (layout.y_bounds[b], layout.y_bounds[b + 1]);
            let y = layout.to_param(flange, rim, i, b, is_top, p3).y;
            ((y - y0) / (y1 - y0)).clamp(0.0, 1.0)
        }
        CylSeam::EndCap(end_ix, b) => {
            let seg_ix = if end_ix == 0 { 0 } else { n_edges - 1 };
            let (y0, y1) = (layout.y_bounds[b], layout.y_bounds[b + 1]);
            let y = layout.to_param(flange, rim, seg_ix, b, is_top, p3).y;
            ((y - y0) / (y1 - y0)).clamp(0.0, 1.0)
        }
    }
}

fn seam_regions(seam_id: CylSeam, n_edges: usize, sheet_band: usize, n_bands: usize, has_bottom: bool) -> (CylRegion, CylRegion) {
    match seam_id {
        CylSeam::BottomRim(i) => (CylRegion::Panel(i, 0), CylRegion::BottomRim(if has_bottom { i } else { 0 })),
        CylSeam::Horizontal(i, b) => (CylRegion::Panel(i, b - 1), CylRegion::Panel(i, b)),
        CylSeam::TopTip(i) => (CylRegion::Panel(i, n_bands - 1), CylRegion::TopTip(i)),
        CylSeam::EndCap(end_ix, b) => {
            let seg = if end_ix == 0 { 0 } else { n_edges - 1 };
            let cap = if b < sheet_band {
                CylRegion::BottomCap(end_ix)
            } else if b == sheet_band {
                CylRegion::GapCap(end_ix)
            } else {
                CylRegion::EndCap(end_ix)
            };
            (CylRegion::Panel(seg, b), cap)
        }
        CylSeam::Station(i, b) => (CylRegion::Panel((i + n_edges - 1) % n_edges, b), CylRegion::Panel(i, b)),
    }
}

#[derive(Clone, Copy)]
struct SeamSub {
    top_a: TopoId,
    top_b: TopoId,
    bot_a: TopoId,
    bot_b: TopoId,
    t0: f64,
    t1: f64,
    curve_top: Option<Curve>,
    curve_bot: Option<Curve>,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn cut_cyl_rim_flange(
    flange: &PathFlange,
    rim: &RimBase,
    feature: TopoId,
    sketch: &Placed,
    closed: Option<&Placed>,
    chains: &[(String, Vec<ChainPiece>)],
    kerf: f64,
) -> Result<PathFlange, BrepError> {
    let face = sketch.face.ok_or_else(|| BrepError::Sketch("a rim flange cut needs a sketch on its flat blank or 3D face".into()))?;
    let mut alias_to_orig: BTreeMap<TopoId, TopoId> = BTreeMap::new();
    for &(alias, orig) in &flange.face_aliases {
        alias_to_orig.insert(alias, orig);
    }
    let orig_face = alias_to_orig.get(&face).copied().unwrap_or(face);

    #[derive(Clone, Copy)]
    enum SketchMode {
        FlatBlank,
        CylinderFace { seg_ix: usize, is_top: bool },
        PlanarFace { seg_ix: usize, band: usize, is_top: bool, exact_2d: bool },
    }

    let sheet_band = rim.bottom.as_ref().map_or(0, |b| b.spans.len());
    let mode = if sketch.on_blank {
        SketchMode::FlatBlank
    } else if sketch.developed.is_some() {
        let Some((seg_ix, is_top)) = rim.segments.iter().enumerate().find_map(|(i, seg)| {
            if seg.sel_face == orig_face {
                Some((i, true))
            } else if seg.opp_face == orig_face {
                Some((i, false))
            } else {
                None
            }
        }) else {
            return Err(BrepError::Unsupported("a developed cut on a rim flange needs a cylindrical sheet face".into()));
        };
        SketchMode::CylinderFace { seg_ix, is_top }
    } else {
        let mut found: Option<(usize, usize, bool)> = rim.segments.iter().enumerate().find_map(|(i, seg)| {
            if seg.sel_face == orig_face {
                Some((i, sheet_band, true))
            } else if seg.opp_face == orig_face {
                Some((i, sheet_band, false))
            } else {
                None
            }
        });
        if found.is_none() {
            let m = flange.profile_spans.len();
            let flange_role = |tag: &str, base: TopoId, index: u64| TopoId::derive(tag).id(flange.feature).id(base).index(index).finish();
            for (seg_ix, &edge_id) in flange.path.iter().enumerate() {
                for s_ix in 0..m {
                    if orig_face == flange_role("cyl_flange.top", edge_id, s_ix as u64) {
                        found = Some((seg_ix, sheet_band + 1 + s_ix, true));
                        break;
                    }
                    if orig_face == flange_role("cyl_flange.bot", edge_id, s_ix as u64) {
                        found = Some((seg_ix, sheet_band + 1 + s_ix, false));
                        break;
                    }
                }
                if found.is_some() {
                    break;
                }
            }
        }
        if found.is_none()
            && let Some(bot) = &rim.bottom
        {
            let bot_role = |tag: &str, base: TopoId, index: u64| TopoId::derive(tag).id(bot.feature).id(base).index(index).finish();
            for (seg_ix, &edge_id) in bot.path.iter().enumerate() {
                for s_ix in 0..bot.spans.len() {
                    if orig_face == bot_role("cyl_flange.top", edge_id, s_ix as u64) {
                        found = Some((seg_ix, sheet_band - 1 - s_ix, true));
                        break;
                    }
                    if orig_face == bot_role("cyl_flange.bot", edge_id, s_ix as u64) {
                        found = Some((seg_ix, sheet_band - 1 - s_ix, false));
                        break;
                    }
                }
                if found.is_some() {
                    break;
                }
            }
        }
        let Some((seg_ix, band, is_top)) = found else {
            return Err(BrepError::Unsupported("a cut on a rim flange needs a sketch on its flat blank, sheet face, or planar flange face".into()));
        };
        let face_ix = flange.body.faces().binary_search_by_key(&face, |f| f.id).map_err(|_| BrepError::LostReference("sketch face".into()))?;
        if !matches!(flange.body.faces()[face_ix].surface, Surface::Plane(_)) {
            return Err(BrepError::Unsupported("a 3D face cut on a rim flange needs a planar face or cylinder face".into()));
        }
        let exact_2d = matches!(rim.segments[seg_ix].kind, RimSegKind::Line { .. });
        SketchMode::PlanarFace { seg_ix, band, is_top, exact_2d }
    };

    let k = sketch.k_factor.unwrap_or_else(|| flange.cuts.last().map_or(0.5, |c| c.k_factor));
    if !(0.0..=1.0).contains(&k) {
        return Err(BrepError::Degenerate(format!("a K-factor lies between 0 and 1, got {k}")));
    }
    let layout = CylLayout::new(flange, rim, k)?;
    let seams = build_cyl_seams(flange, &layout);

    // Map sketch 2D coordinates to canonical blank `(x, y)` coordinates.
    let mut raw_loops: Vec<Vec<FlatCutEdge>> = Vec::new();
    let push_ccw = |raw_loops: &mut Vec<Vec<FlatCutEdge>>, mut edges: Vec<FlatCutEdge>| {
        if loop_to_profile(&edges).area() < 0.0 {
            edges = reverse_edges(&edges);
        }
        raw_loops.push(edges);
    };

    match mode {
        SketchMode::FlatBlank => {
            let flip_ccw = sketch.frame[3].z < 0.0;
            let to_canon = |p2: Vec2| {
                let p3 = sketch.frame[0] + sketch.frame[1] * p2.x + sketch.frame[2] * p2.y;
                Vec2::new(p3.x, p3.y)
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
                    push_ccw(&mut raw_loops, edges);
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
                let slot_edges: Vec<[Vec2; 2]> = seams.iter().map(|(_, e)| e.ends).collect();
                for (name, pieces) in mapped_chains {
                    let ring = crate::bent::slot(feature, name, pieces, kerf, &slot_edges)?;
                    let n = ring.points.len();
                    let edges = (0..n)
                        .map(|i| FlatCutEdge { ends: [ring.points[i], ring.points[(i + 1) % n]], arc: ring.arcs[i].map(|a| (a.center, a.ccw)) })
                        .collect();
                    push_ccw(&mut raw_loops, edges);
                }
            }
        }
        SketchMode::PlanarFace { seg_ix, band, is_top, exact_2d: true } => {
            let to_canon = |p2: Vec2| {
                let p3 = sketch.frame[0] + sketch.frame[1] * p2.x + sketch.frame[2] * p2.y;
                layout.to_param(flange, rim, seg_ix, band, is_top, p3)
            };
            let o = to_canon(Vec2::new(0.0, 0.0));
            let ex = to_canon(Vec2::new(1.0, 0.0));
            let ey = to_canon(Vec2::new(0.0, 1.0));
            let det = (ex.x - o.x) * (ey.y - o.y) - (ex.y - o.y) * (ey.x - o.x);
            let flip_ccw = det < 0.0;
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
                    push_ccw(&mut raw_loops, edges);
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
                let slot_edges: Vec<[Vec2; 2]> = seams.iter().map(|(_, e)| e.ends).collect();
                for (name, pieces) in mapped_chains {
                    let ring = crate::bent::slot(feature, name, pieces, kerf, &slot_edges)?;
                    let n = ring.points.len();
                    let edges = (0..n)
                        .map(|i| FlatCutEdge { ends: [ring.points[i], ring.points[(i + 1) % n]], arc: ring.arcs[i].map(|a| (a.center, a.ccw)) })
                        .collect();
                    push_ccw(&mut raw_loops, edges);
                }
            }
        }
        SketchMode::CylinderFace { .. } | SketchMode::PlanarFace { exact_2d: false, .. } => {
            let map_pt = |p2: Vec2| -> Vec2 {
                match mode {
                    SketchMode::CylinderFace { seg_ix, is_top } => {
                        let Some(dev) = sketch.developed.as_deref() else {
                            return Vec2::new(0.0, 0.0);
                        };
                        let p3 = dev.point(p2, dev.radius);
                        layout.to_param(flange, rim, seg_ix, layout.sheet_band, is_top, p3)
                    }
                    SketchMode::PlanarFace { seg_ix, band, is_top, .. } => {
                        let p3 = sketch.frame[0] + sketch.frame[1] * p2.x + sketch.frame[2] * p2.y;
                        layout.to_param(flange, rim, seg_ix, band, is_top, p3)
                    }
                    SketchMode::FlatBlank => unreachable!(),
                }
            };
            let append_ring = |raw_loops: &mut Vec<Vec<FlatCutEdge>>, ring: &ProfileLoop| {
                let n = ring.points.len();
                let mut edges = Vec::new();
                for i in 0..n {
                    let a = ring.points[i];
                    let b = ring.points[(i + 1) % n];
                    let src = FlatCutEdge { ends: [a, b], arc: ring.arcs[i].map(|arc| (arc.center, arc.ccw)) };
                    let n_sub = if let Some((c, ccw)) = src.arc {
                        let full = libm::hypot(b.x - a.x, b.y - a.y) < 1e-6;
                        let sweep = arc_sweep(c, a, b, ccw).abs();
                        (sweep / (PI / 12.0)).ceil().max(if full { 24.0 } else { 2.0 }) as usize
                    } else {
                        let len = libm::hypot(b.x - a.x, b.y - a.y);
                        (len / 3.0).ceil().clamp(1.0, 24.0) as usize
                    };
                    let mut pts = Vec::with_capacity(n_sub + 1);
                    for s_i in 0..=n_sub {
                        pts.push(map_pt(eval_edge(src, s_i as f64 / n_sub as f64).0));
                    }
                    // Unwrap across the `0 / circ_len` seam only if needed? No, open cylinder doesn't wrap.
                    for w in pts.windows(2) {
                        if libm::hypot(w[1].x - w[0].x, w[1].y - w[0].y) > 1e-8 {
                            edges.push(FlatCutEdge { ends: [w[0], w[1]], arc: None });
                        }
                    }
                }
                if !edges.is_empty() {
                    push_ccw(raw_loops, edges);
                }
            };
            if let Some(closed_sketch) = closed {
                for f in &profile_loops(feature, closed_sketch)? {
                    append_ring(&mut raw_loops, &f.ring);
                }
            }
            for (name, pieces) in chains {
                let ring = crate::bent::slot(feature, name, pieces.clone(), kerf, &[])?;
                append_ring(&mut raw_loops, &ring);
            }
        }
    }

    // Reject overlaps with existing cuts.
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

    // Intersect cut loops with all seams and keep sub-edges inside the blank rectangle.
    let outer_rect = [
        FlatCutEdge { ends: [Vec2::new(0.0, 0.0), Vec2::new(layout.circ_len, 0.0)], arc: None },
        FlatCutEdge { ends: [Vec2::new(layout.circ_len, 0.0), Vec2::new(layout.circ_len, layout.total_h())], arc: None },
        FlatCutEdge { ends: [Vec2::new(layout.circ_len, layout.total_h()), Vec2::new(0.0, layout.total_h())], arc: None },
        FlatCutEdge { ends: [Vec2::new(0.0, layout.total_h()), Vec2::new(0.0, 0.0)], arc: None },
    ];
    let outer_prof = loop_to_profile(&outer_rect);
    let mut cut_sub_edges: Vec<((usize, usize), FlatCutEdge)> = Vec::new();
    let mut seam_crossings: BTreeMap<CylSeam, Vec<(f64, Vec2)>> = BTreeMap::new();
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
                        touches_bw = true;
                    }
                }
            }
            ts.sort_by(f64::total_cmp);
            ts.dedup_by(|a, b| (*a - *b).abs() < 1e-7);
            for sub in split_edge_at(e, &ts) {
                let mid = eval_edge(sub, 0.5).0;
                if outer_prof.winding(mid) != 0 {
                    any_inside = true;
                    let reg = layout.classify(mid);
                    if reg.1 != layout.sheet_band {
                        touches_bw = true;
                    }
                    cut_sub_edges.push((reg, sub));
                }
            }
        }
        if !any_inside {
            return Err(BrepError::Degenerate("the cut lies outside the sheet".into()));
        }
        loop_records.push(FlatCutLoop { edges: lp, touches_bend_or_wall: touches_bw });
    }

    build_cyl_cut_body(flange, rim, feature, k, &layout, &seams, &cut_sub_edges, &seam_crossings, loop_records)
}

#[allow(clippy::too_many_arguments)]
fn build_cyl_cut_body(
    flange: &PathFlange,
    rim: &RimBase,
    feature: TopoId,
    k: f64,
    layout: &CylLayout,
    seams: &[(CylSeam, FlatCutEdge)],
    cut_sub_edges: &[((usize, usize), FlatCutEdge)],
    seam_crossings: &BTreeMap<CylSeam, Vec<(f64, Vec2)>>,
    loop_records: Vec<FlatCutLoop>,
) -> Result<PathFlange, BrepError> {
    let body = &flange.body;
    let half = |h: Ix| body.half_edges()[h as usize];
    let role = |tag: &str, base: TopoId, index: u64| TopoId::derive(tag).id(feature).id(base).index(index).finish();

    let mut vertices: Vec<Vertex> = body.vertices().iter().map(|v| Vertex { id: v.id, point: v.point }).collect();
    let mut v_pos: BTreeMap<TopoId, Vec3> = vertices.iter().map(|v| (v.id, v.point)).collect();
    let mut new_curves: Vec<CurveSpec> = Vec::new();
    let mut alias_to_orig: BTreeMap<TopoId, TopoId> = BTreeMap::new();
    for &(alias, orig) in &flange.face_aliases {
        alias_to_orig.insert(alias, orig);
    }

    // Identify every face in `body` by its region and side (`is_top`).
    let m = flange.profile_spans.len();
    let n_edges = layout.x_bounds.len() - 1;
    let sheet_band = layout.sheet_band;
    let n_bands = layout.n_bands();
    let has_bottom = rim.bottom.is_some();
    let mut expected: BTreeMap<TopoId, (CylRegion, bool)> = BTreeMap::new();
    for (i, seg) in rim.segments.iter().enumerate() {
        expected.entry(seg.sel_face).or_insert((CylRegion::Panel(i, sheet_band), true));
        expected.entry(seg.opp_face).or_insert((CylRegion::Panel(i, sheet_band), false));
    }
    let flange_role = |tag: &str, base: TopoId, index: u64| TopoId::derive(tag).id(flange.feature).id(base).index(index).finish();
    for (i, &edge_id) in flange.path.iter().enumerate() {
        for s_ix in 0..m {
            expected.insert(flange_role("cyl_flange.top", edge_id, s_ix as u64), (CylRegion::Panel(i, sheet_band + 1 + s_ix), true));
            expected.insert(flange_role("cyl_flange.bot", edge_id, s_ix as u64), (CylRegion::Panel(i, sheet_band + 1 + s_ix), false));
        }
        expected.insert(flange_role("cyl_flange.tip", edge_id, 0), (CylRegion::TopTip(i), true));
    }
    expected.insert(flange_role("cyl_flange.cap", flange.feature, 0), (CylRegion::EndCap(0), true));
    expected.insert(flange_role("cyl_flange.cap", flange.feature, 1), (CylRegion::EndCap(1), true));
    if let Some(bot) = &rim.bottom {
        let bot_role = |tag: &str, base: TopoId, index: u64| TopoId::derive(tag).id(bot.feature).id(base).index(index).finish();
        for (i, &edge_id) in bot.path.iter().enumerate() {
            for s_ix in 0..bot.spans.len() {
                expected.insert(bot_role("cyl_flange.top", edge_id, s_ix as u64), (CylRegion::Panel(i, sheet_band - 1 - s_ix), true));
                expected.insert(bot_role("cyl_flange.bot", edge_id, s_ix as u64), (CylRegion::Panel(i, sheet_band - 1 - s_ix), false));
            }
            expected.insert(bot_role("cyl_flange.tip", edge_id, 0), (CylRegion::BottomRim(i), true));
        }
    }

    let start_p0 = rim.start_p0();
    let start_t = rim.start_tangent();
    let end_p = rim.end_p();
    let end_t = rim.end_tangent();

    let mut face_to_region: BTreeMap<TopoId, (CylRegion, bool)> = BTreeMap::new();
    for (f_ix, f) in body.faces().iter().enumerate() {
        let orig_id = alias_to_orig.get(&f.id).copied().unwrap_or(f.id);
        if let Some(&info) = expected.get(&orig_id) {
            face_to_region.insert(f.id, info);
            continue;
        }
        if let Surface::Plane(pl) = f.surface {
            if !has_bottom && nearly_parallel(pl.normal, rim.rim_dir) {
                face_to_region.insert(f.id, (CylRegion::BottomRim(0), true));
                continue;
            }
            if !flange.closed {
                let matches_start =
                    nearly_parallel(pl.normal, start_t) && pl.normal.dot(start_t) < 0.0 && (pl.origin - start_p0).dot(start_t).abs() < 1e-3;
                let matches_end = nearly_parallel(pl.normal, end_t) && pl.normal.dot(end_t) > 0.0 && (pl.origin - end_p).dot(end_t).abs() < 1e-3;
                if matches_start || matches_end {
                    let end_ix = usize::from(matches_end && !matches_start);
                    let mut u_min = f64::INFINITY;
                    let mut u_max = f64::NEG_INFINITY;
                    for l in body.face_loops(f_ix as Ix) {
                        for h in body.loop_half_edges(l) {
                            let u = (body.point(half(h).origin) - rim.rim_origin).dot(rim.rim_dir);
                            u_min = u_min.min(u);
                            u_max = u_max.max(u);
                        }
                    }
                    if has_bottom && u_min < -rim.height - 1e-4 {
                        face_to_region.insert(f.id, (CylRegion::BottomCap(end_ix), true));
                    } else if u_max <= 1e-4 {
                        face_to_region.insert(f.id, (CylRegion::GapCap(end_ix), true));
                    } else {
                        face_to_region.insert(f.id, (CylRegion::EndCap(end_ix), true));
                    }
                    continue;
                }
            }
        }
        face_to_region.insert(f.id, (CylRegion::CutWall, true));
    }

    let region_faces = |reg: CylRegion, is_top: bool| -> Vec<TopoId> {
        let side_match = if matches!(reg, CylRegion::Panel(..)) { is_top } else { true };
        body.faces().iter().filter(|f| face_to_region.get(&f.id) == Some(&(reg, side_match))).map(|f| f.id).collect()
    };

    // Match each seam to its edges in `body`.
    let mut seam_edge_map: BTreeMap<CylSeam, Vec<SeamSub>> = BTreeMap::new();
    for &(seam_id, seam_edge) in seams {
        let (reg_a, reg_b) = seam_regions(seam_id, n_edges, sheet_band, n_bands, has_bottom);
        let top_a_faces: BTreeSet<TopoId> = region_faces(reg_a, true).into_iter().collect();
        let top_b_faces: BTreeSet<TopoId> = region_faces(reg_b, true).into_iter().collect();
        let bot_a_faces: BTreeSet<TopoId> = region_faces(reg_a, false).into_iter().collect();
        let bot_b_faces: BTreeSet<TopoId> = region_faces(reg_b, false).into_iter().collect();

        let find_edges = |fa: &BTreeSet<TopoId>, fb: &BTreeSet<TopoId>, is_top: bool| -> Vec<(TopoId, TopoId, f64, f64, Option<Curve>)> {
            let mut out = Vec::new();
            for e in body.edges() {
                let h = e.half;
                let t = half(h).twin;
                let f1 = body.faces()[body.loops()[half(h).loop_ix as usize].face as usize].id;
                let f2 = body.faces()[body.loops()[half(t).loop_ix as usize].face as usize].id;
                if (fa.contains(&f1) && fb.contains(&f2)) || (fa.contains(&f2) && fb.contains(&f1)) {
                    let va = body.vertices()[half(h).origin as usize].id;
                    let vb = body.vertices()[half(body.next(h)).origin as usize].id;
                    let ta = seam_param_3d(flange, rim, layout, seam_id, is_top, body.point(half(h).origin));
                    let tb = seam_param_3d(flange, rim, layout, seam_id, is_top, body.point(half(body.next(h)).origin));
                    let curve = body.edge_curve(e);
                    if ta <= tb {
                        out.push((va, vb, ta, tb, curve));
                    } else {
                        out.push((vb, va, tb, ta, curve.map(|c| c.reversed())));
                    }
                }
            }
            out.sort_by(|a, b| a.2.total_cmp(&b.2));
            out
        };

        let top_list = find_edges(&top_a_faces, &top_b_faces, true);
        let bot_list = find_edges(&bot_a_faces, &bot_b_faces, false);
        let _ = seam_edge;
        let mut subs = Vec::new();
        for (t_e, b_e) in top_list.iter().zip(bot_list.iter()) {
            subs.push(SeamSub { top_a: t_e.0, top_b: t_e.1, bot_a: b_e.0, bot_b: b_e.1, t0: t_e.2, t1: t_e.3, curve_top: t_e.4, curve_bot: b_e.4 });
        }
        if !subs.is_empty() {
            seam_edge_map.insert(seam_id, subs);
        }
    }

    let mut split_edge_replacements: BTreeMap<(TopoId, TopoId), Vec<[TopoId; 2]>> = BTreeMap::new();
    let loop_profs: Vec<ProfileLoop> = loop_records.iter().map(|l| loop_to_profile(&l.edges)).collect();
    let point_inside_any_cut = |p: Vec2| loop_profs.iter().any(|lp| lp.winding(p) != 0);

    let mut seam_crossing_verts: BTreeMap<CylSeam, Vec<(f64, TopoId, TopoId)>> = BTreeMap::new();
    let mut affected_faces: BTreeSet<TopoId> = BTreeSet::new();
    let mut thickness_bridges: BTreeMap<TopoId, Vec<(TopoId, TopoId)>> = BTreeMap::new();

    for (seam_ix, &(seam_id, seam_edge)) in seams.iter().enumerate() {
        let mut sorted = seam_crossings.get(&seam_id).cloned().unwrap_or_default();
        sorted.sort_by(|a, b| a.0.total_cmp(&b.0));
        sorted.dedup_by(|a, b| (a.0 - b.0).abs() < 1e-7);

        let (seg_for_eval, band_for_eval) = match seam_id {
            CylSeam::BottomRim(i) => (i, 0),
            CylSeam::Horizontal(i, b) => (i, b),
            CylSeam::TopTip(i) => (i, n_bands - 1),
            CylSeam::Station(i, b) => (i, b),
            CylSeam::EndCap(end_ix, b) => (if end_ix == 0 { 0 } else { n_edges - 1 }, b),
        };
        let mut v_list = Vec::with_capacity(sorted.len());
        for (idx, &(t, pt2)) in sorted.iter().enumerate() {
            let (p_top, _, _) = layout.eval_3d(flange, rim, seg_for_eval, band_for_eval, pt2, true);
            let (p_bot, _, _) = layout.eval_3d(flange, rim, seg_for_eval, band_for_eval, pt2, false);
            let id_top = role("cyl_flange.cut_seam_v", feature, ((seam_ix as u64) << 20) | ((idx as u64) << 1));
            let id_bot = role("cyl_flange.cut_seam_v", feature, ((seam_ix as u64) << 20) | ((idx as u64) << 1) | 1);
            vertices.push(Vertex { id: id_top, point: p_top });
            vertices.push(Vertex { id: id_bot, point: p_bot });
            v_pos.insert(id_top, p_top);
            v_pos.insert(id_bot, p_bot);
            v_list.push((t, id_top, id_bot));
        }
        if !v_list.is_empty() {
            seam_crossing_verts.insert(seam_id, v_list.clone());
        }

        let Some(sub_edges) = seam_edge_map.get(&seam_id) else {
            if !v_list.is_empty() {
                return Err(BrepError::Unsupported("seam edge not found for rim cut".into()));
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
                }
            }
            if !inside_crossings.is_empty() || kept_top.len() != 1 {
                new_curves.extend(sub_curves);
                split_edge_replacements.insert((sub.top_a, sub.top_b), kept_top);
                split_edge_replacements.insert((sub.bot_a, sub.bot_b), kept_bot);
                let (ra, rb) = seam_regions(seam_id, n_edges, sheet_band, n_bands, has_bottom);
                for reg in [ra, rb] {
                    affected_faces.extend(region_faces(reg, true));
                    affected_faces.extend(region_faces(reg, false));
                }
                if matches!(seam_id, CylSeam::BottomRim(_) | CylSeam::TopTip(_) | CylSeam::EndCap(..)) {
                    let wall_reg = rb;
                    for wf in region_faces(wall_reg, true) {
                        for &(_, vt, vb) in &inside_crossings {
                            thickness_bridges.entry(wf).or_default().push((vt, vb));
                        }
                    }
                }
            }
        }
    }

    let find_seam_vert = |pt: Vec2| -> Option<(TopoId, TopoId)> {
        for &(seam_id, seam_edge) in seams {
            if let Some(t) = edge_param(seam_edge, pt)
                && let Some(list) = seam_crossing_verts.get(&seam_id)
                && let Some(&(_, vt, vb)) = list.iter().find(|&&(lt, _, _)| (lt - t).abs() < 1e-6)
            {
                return Some((vt, vb));
            }
        }
        None
    };

    // Build Hermite Cubic edges and Bicubic walls for every cut sub-edge.
    let mut region_cut_edges: BTreeMap<(usize, usize, bool), Vec<[TopoId; 2]>> = BTreeMap::new();
    let mut wall_faces: Vec<FaceSpec> = Vec::new();
    let mut vert_cache: Vec<(Vec2, TopoId, TopoId)> = Vec::new();

    for (edge_ix, &((station_ix, band), edge)) in cut_sub_edges.iter().enumerate() {
        let arc_turn = edge.arc.map_or(0.0, |(c, ccw)| arc_sweep(c, edge.ends[0], edge.ends[1], ccw).abs());
        let dx_span = (edge.ends[1].x - edge.ends[0].x).abs();
        let r_n = layout.r_neutrals[station_ix];
        let n_theta = if r_n > 1e-9 { (dx_span / (r_n * (PI / 6.0))).ceil() as usize } else { 1 };
        let n_bend = if matches!(layout.span_for_band(flange, rim, band), Some(ProfileSpan::Bend { .. })) {
            let dy_span = (edge.ends[1].y - edge.ends[0].y).abs();
            let band_h = (layout.y_bounds[band + 1] - layout.y_bounds[band]).max(1e-9);
            ((dy_span / band_h) * 4.0).ceil() as usize
        } else {
            1
        };
        let n_arc = if edge.arc.is_some() { (arc_turn / (PI / 4.0)).ceil().max(8.0) as usize } else { 1 };
        let n_sub = n_theta.max(n_bend).max(n_arc).max(1);

        let mut get_or_make_vert = |pt: Vec2, sub_k: usize| -> (TopoId, TopoId, Vec3, Vec3) {
            if let Some((vt, vb)) = find_seam_vert(pt) {
                return (vt, vb, v_pos[&vt], v_pos[&vb]);
            }
            if let Some(&(_, vt, vb)) = vert_cache.iter().find(|&&(p, _, _)| libm::hypot(p.x - pt.x, p.y - pt.y) < 1e-6) {
                return (vt, vb, v_pos[&vt], v_pos[&vb]);
            }
            let (p_top, _, _) = layout.eval_3d(flange, rim, station_ix, band, pt, true);
            let (p_bot, _, _) = layout.eval_3d(flange, rim, station_ix, band, pt, false);
            let vt = role("cyl_flange.cut_v", feature, ((edge_ix as u64) << 17) | ((sub_k as u64) << 1));
            let vb = role("cyl_flange.cut_v", feature, ((edge_ix as u64) << 17) | ((sub_k as u64) << 1) | 1);
            vertices.push(Vertex { id: vt, point: p_top });
            vertices.push(Vertex { id: vb, point: p_bot });
            v_pos.insert(vt, p_top);
            v_pos.insert(vb, p_bot);
            vert_cache.push((pt, vt, vb));
            (vt, vb, p_top, p_bot)
        };

        for k_sub in 0..n_sub {
            let t0 = k_sub as f64 / n_sub as f64;
            let t1 = (k_sub + 1) as f64 / n_sub as f64;
            let dt = t1 - t0;
            let (q_a, dq_a_raw) = eval_edge(edge, t0);
            let (q_b, dq_b_raw) = eval_edge(edge, t1);
            let (va_top, va_bot, p_top_a, p_bot_a) = get_or_make_vert(q_a, k_sub);
            let (vb_top, vb_bot, p_top_b, p_bot_b) = get_or_make_vert(q_b, k_sub + 1);
            if va_top == vb_top {
                continue;
            }

            region_cut_edges.entry((station_ix, band, true)).or_default().push([va_top, vb_top]);
            region_cut_edges.entry((station_ix, band, false)).or_default().push([vb_bot, va_bot]);

            let (_, dp_dx_ta, dp_dy_ta) = layout.eval_3d(flange, rim, station_ix, band, q_a, true);
            let (_, dp_dx_tb, dp_dy_tb) = layout.eval_3d(flange, rim, station_ix, band, q_b, true);
            let (_, dp_dx_ba, dp_dy_ba) = layout.eval_3d(flange, rim, station_ix, band, q_a, false);
            let (_, dp_dx_bb, dp_dy_bb) = layout.eval_3d(flange, rim, station_ix, band, q_b, false);

            let d_top_a = dp_dx_ta * (dq_a_raw.x * dt) + dp_dy_ta * (dq_a_raw.y * dt);
            let d_top_b = dp_dx_tb * (dq_b_raw.x * dt) + dp_dy_tb * (dq_b_raw.y * dt);
            let d_bot_a = dp_dx_ba * (dq_a_raw.x * dt) + dp_dy_ba * (dq_a_raw.y * dt);
            let d_bot_b = dp_dx_bb * (dq_b_raw.x * dt) + dp_dy_bb * (dq_b_raw.y * dt);

            let c_top = Cubic::hermite([p_top_a, p_top_b], [d_top_a, d_top_b]);
            let c_bot = Cubic::hermite([p_bot_a, p_bot_b], [d_bot_a, d_bot_b]);
            new_curves.push(CurveSpec { from: va_top, to: vb_top, curve: Curve::Cubic(c_top) });
            new_curves.push(CurveSpec { from: va_bot, to: vb_bot, curve: Curve::Cubic(c_bot) });

            let patch = Bicubic::hermite([
                [p_top_b, -d_top_b, p_bot_b - p_top_b, -(d_bot_b - d_top_b)],
                [p_bot_b, -d_bot_b, p_bot_b - p_top_b, -(d_bot_b - d_top_b)],
                [p_top_a, -d_top_a, p_bot_a - p_top_a, -(d_bot_a - d_top_a)],
                [p_bot_a, -d_bot_a, p_bot_a - p_top_a, -(d_bot_a - d_top_a)],
            ]);
            let wall_id = role("cyl_flange.cut_wall", feature, ((edge_ix as u64) << 16) | (k_sub as u64));
            wall_faces.push(FaceSpec { id: wall_id, surface: Surface::Bicubic(patch), loops: vec![vec![vb_top, va_top, va_bot, vb_bot]] });
        }
    }

    for &(station_ix, band, is_top) in region_cut_edges.keys() {
        affected_faces.extend(region_faces(CylRegion::Panel(station_ix, band), is_top));
    }

    // Reconstruct affected faces and keep unaffected ones.
    let mut new_aliases: Vec<(TopoId, TopoId)> = Vec::new();
    let mut faces: Vec<FaceSpec> = Vec::with_capacity(body.faces().len() + wall_faces.len());
    type CylRegionGroup = (TopoId, Surface, Vec<[TopoId; 2]>);
    let mut region_groups: BTreeMap<(usize, usize, bool), CylRegionGroup> = BTreeMap::new();

    for (f_ix, f) in body.faces().iter().enumerate() {
        if !affected_faces.contains(&f.id) {
            faces.push(FaceSpec {
                id: f.id,
                surface: f.surface,
                loops: body
                    .face_loops(f_ix as Ix)
                    .map(|l| body.loop_half_edges(l).map(|h| body.vertices()[half(h).origin as usize].id).collect())
                    .collect(),
            });
            continue;
        }
        let Some(&(reg, is_top)) = face_to_region.get(&f.id) else { continue };
        match reg {
            CylRegion::Panel(station_ix, band) => {
                let mut directed: Vec<[TopoId; 2]> = Vec::new();
                for l in body.face_loops(f_ix as Ix) {
                    let vs: Vec<TopoId> = body.loop_half_edges(l).map(|h| body.vertices()[half(h).origin as usize].id).collect();
                    for w in 0..vs.len() {
                        let a = vs[w];
                        let b = vs[(w + 1) % vs.len()];
                        if let Some(rep) = split_edge_replacements.get(&(a, b)) {
                            directed.extend(rep.iter().copied());
                        } else if let Some(rep) = split_edge_replacements.get(&(b, a)) {
                            directed.extend(rep.iter().rev().map(|&[x, y]| [y, x]));
                        } else {
                            directed.push([a, b]);
                        }
                    }
                }
                let entry = region_groups
                    .entry((station_ix, band, is_top))
                    .or_insert_with(|| (alias_to_orig.get(&f.id).copied().unwrap_or(f.id), f.surface, Vec::new()));
                entry.2.extend(directed);
            }
            CylRegion::BottomRim(_) | CylRegion::TopTip(_) | CylRegion::BottomCap(_) | CylRegion::GapCap(_) | CylRegion::EndCap(_) => {
                let mut directed: Vec<[TopoId; 2]> = Vec::new();
                for l in body.face_loops(f_ix as Ix) {
                    let vs: Vec<TopoId> = body.loop_half_edges(l).map(|h| body.vertices()[half(h).origin as usize].id).collect();
                    for w in 0..vs.len() {
                        let a = vs[w];
                        let b = vs[(w + 1) % vs.len()];
                        if let Some(rep) = split_edge_replacements.get(&(a, b)) {
                            directed.extend(rep.iter().copied());
                        } else if let Some(rep) = split_edge_replacements.get(&(b, a)) {
                            directed.extend(rep.iter().rev().map(|&[x, y]| [y, x]));
                        } else {
                            directed.push([a, b]);
                        }
                    }
                }
                if let Some(bridges) = thickness_bridges.get(&f.id) {
                    // Orient bridges using `directed` open endpoints.
                    let mut in_deg: BTreeMap<TopoId, usize> = BTreeMap::new();
                    let mut out_deg: BTreeMap<TopoId, usize> = BTreeMap::new();
                    for &[a, b] in &directed {
                        *out_deg.entry(a).or_default() += 1;
                        *in_deg.entry(b).or_default() += 1;
                    }
                    for &(vt, vb) in bridges {
                        if in_deg.get(&vt).copied().unwrap_or(0) > out_deg.get(&vt).copied().unwrap_or(0) {
                            directed.push([vt, vb]);
                        } else {
                            directed.push([vb, vt]);
                        }
                    }
                }
                let loops = trace_cycles(&directed)?;
                if loops.len() == 1 {
                    faces.push(FaceSpec { id: f.id, surface: f.surface, loops });
                } else {
                    for (split_ix, lp) in loops.into_iter().enumerate() {
                        let fid = if split_ix == 0 { f.id } else { role("cyl_flange.wall_split", f.id, split_ix as u64) };
                        if split_ix > 0 {
                            new_aliases.push((fid, alias_to_orig.get(&f.id).copied().unwrap_or(f.id)));
                        }
                        faces.push(FaceSpec { id: fid, surface: f.surface, loops: vec![lp] });
                    }
                }
            }
            CylRegion::CutWall => {}
        }
    }

    for ((station_ix, band, is_top), (orig_id, surface, mut directed)) in region_groups {
        if let Some(cuts) = region_cut_edges.get(&(station_ix, band, is_top)) {
            directed.extend(cuts.iter().copied());
        }
        let cycles = trace_cycles(&directed)?;
        // Classify outer vs inner loops in cylindrical `(x, y)` parameter space.
        let cycle_area = |ring: &[TopoId]| -> f64 {
            let pts: Vec<Vec2> =
                ring.iter().filter_map(|id| v_pos.get(id).map(|&p| layout.to_param(flange, rim, station_ix, band, is_top, p))).collect();
            let mut a = 0.0;
            for w in 0..pts.len() {
                let p = pts[w];
                let q = pts[(w + 1) % pts.len()];
                a += p.x * q.y - q.x * p.y;
            }
            0.5 * a
        };

        // On `top`, outer loop has negative `(x, y)` area; on `bot`, outer loop has positive `(x, y)` area.
        let mut outers = Vec::new();
        let mut inners = Vec::new();
        for ring in cycles {
            let a = cycle_area(&ring);
            let is_outer = if is_top { a < 0.0 } else { a > 0.0 };
            if is_outer {
                outers.push(ring);
            } else {
                inners.push(ring);
            }
        }
        if outers.len() <= 1 {
            let mut loops = outers;
            loops.extend(inners);
            if !loops.is_empty() {
                faces.push(FaceSpec { id: orig_id, surface, loops });
            }
        } else {
            let outer_profs: Vec<ProfileLoop> = outers
                .iter()
                .map(|ring| ProfileLoop {
                    points: ring.iter().filter_map(|id| v_pos.get(id).map(|&p| layout.to_param(flange, rim, station_ix, band, is_top, p))).collect(),
                    arcs: vec![None; ring.len()],
                    vertices: Vec::new(),
                    sides: Vec::new(),
                })
                .collect();
            let mut grouped: Vec<Vec<Vec<TopoId>>> = outers.into_iter().map(|o| vec![o]).collect();
            for inner in inners {
                let pt = inner
                    .first()
                    .and_then(|id| v_pos.get(id))
                    .map(|&p| layout.to_param(flange, rim, station_ix, band, is_top, p))
                    .unwrap_or(Vec2::new(0.0, 0.0));
                let host = outer_profs.iter().position(|op| op.winding(pt) != 0).unwrap_or(0);
                grouped[host].push(inner);
            }
            for (split_ix, loops) in grouped.into_iter().enumerate() {
                let fid = if split_ix == 0 { orig_id } else { role("cyl_flange.split", orig_id, split_ix as u64) };
                if split_ix > 0 {
                    new_aliases.push((fid, orig_id));
                }
                faces.push(FaceSpec { id: fid, surface, loops });
            }
        }
    }

    faces.extend(wall_faces);

    // Keep existing curves for untouched/retained edges and add new curves, pruning dead ones.
    let mut active_edges: BTreeSet<(TopoId, TopoId)> = BTreeSet::new();
    for f in &faces {
        for lp in &f.loops {
            for w in 0..lp.len() {
                let a = lp[w];
                let b = lp[(w + 1) % lp.len()];
                active_edges.insert((a.min(b), a.max(b)));
            }
        }
    }
    let mut curves: Vec<CurveSpec> = body
        .edges()
        .iter()
        .filter_map(|e| {
            let c = body.edge_curve(e)?;
            let from = body.vertices()[half(e.half).origin as usize].id;
            let to = body.vertices()[half(body.next(e.half)).origin as usize].id;
            active_edges.contains(&(from.min(to), from.max(to))).then_some(CurveSpec { from, to, curve: c })
        })
        .collect();
    curves.extend(new_curves.into_iter().filter(|c| active_edges.contains(&(c.from.min(c.to), c.from.max(c.to)))));

    let used_verts: BTreeSet<TopoId> = faces.iter().flat_map(|f| f.loops.iter().flatten().copied()).collect();
    vertices.retain(|v| used_verts.contains(&v.id));

    let built = build_with_curves(vertices, faces, curves)?;
    let mut out = flange.with_body(built, flange.straight.clone());
    out.cuts.push(PathCut { feature, k_factor: k, loops: loop_records });
    out.face_aliases.extend(new_aliases);
    let _ = n_edges;
    Ok(out)
}
