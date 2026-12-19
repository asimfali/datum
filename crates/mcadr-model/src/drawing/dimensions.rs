//! Associative dimensions on drawing views.

use super::coordinate_key;
use std::collections::{BTreeMap, BTreeSet};

use mcadr_brep::{OrthographicProjection, ProjectedArc, ProjectedCircle, ProjectedCylinder, ProjectedStraightEdge, TopoId};
use mcadr_drawing::dimension::{
    AngularLine, ArcLengthLine, ChamferCallout, DiameterLine, DiameterStyle, DimensionEnd, DimensionLayout, DimensionLine, LinearDimension,
    LinearDirection, LinearMark, RadiusLine, RadiusStyle, RectSectionLine, SharedRadiusLine, SlopeFormat, SlopeLine, SpherePrefix,
};
use mcadr_drawing::font::{FontFace, TextStyle};
use mcadr_drawing::pdf::{Geometry, Stroke};
use mcadr_drawing::sheet::{DimensionStyle, DrawingElement, LeaderStyle, ResolvedLayer, StandardTemplate};
use mcadr_math::{Vec2, orient2d_det, parallel2d};
use mcadr_ops::{Flat, FlatPiece};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub const METADATA_KEY: &str = "drawing.dimensions";
pub const TECHNICAL_REQUIREMENTS_KEY: &str = "drawing.technical_requirements";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DimensionView {
    #[default]
    Flat,
    Front,
    Top,
    Left,
    Instance(u32),
}

impl DimensionView {
    fn is_flat(&self) -> bool {
        *self == Self::Flat
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AnchorKind {
    Start,
    End,
    Center,
    Bend,
    Vertex,
    Edge,
    Middle,
    TangentLeft,
    TangentRight,
    TangentBottom,
    TangentTop,
    RoundedCorner,
}

const TANGENCIES: [AnchorKind; 4] = [AnchorKind::TangentLeft, AnchorKind::TangentRight, AnchorKind::TangentBottom, AnchorKind::TangentTop];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Anchor {
    pub id: String,
    pub kind: AnchorKind,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DrawingDimension {
    #[serde(default, skip_serializing_if = "DimensionView::is_flat")]
    pub view: DimensionView,
    pub anchors: [Anchor; 2],
    pub direction: LinearDirection,
    pub placement: [f64; 2],
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub square: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub from_zero: bool,
    /// Reference size of a closed chain (GOST 2.307-2011, 4.13); marked automatically.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reference: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AngularDimension {
    #[serde(default, skip_serializing_if = "DimensionView::is_flat")]
    pub view: DimensionView,
    /// The first edge is the zero ray of an angular ordinate series (figure 68).
    pub edges: [String; 2],
    pub placement: [f64; 2],
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub from_zero: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reference: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ArcLengthDimension {
    #[serde(default, skip_serializing_if = "DimensionView::is_flat")]
    pub view: DimensionView,
    pub arc: String,
    pub placement: [f64; 2],
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RadiusAnchor {
    pub arc: String,
    pub fraction: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RadiusDimension {
    #[serde(default, skip_serializing_if = "DimensionView::is_flat")]
    pub view: DimensionView,
    pub arc: String,
    /// Relative position along the circular edge, from 0 to 1.
    pub fraction: f64,
    pub placement: [f64; 2],
    #[serde(default, skip_serializing_if = "RadiusStyle::is_short")]
    pub line_style: RadiusStyle,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shared_arcs: Vec<RadiusAnchor>,
    #[serde(default, skip_serializing_if = "SpherePrefix::is_none")]
    pub sphere: SpherePrefix,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DiameterDimension {
    #[serde(default, skip_serializing_if = "DimensionView::is_flat")]
    pub view: DimensionView,
    pub diameter_target: String,
    pub fraction: f64,
    pub placement: [f64; 2],
    #[serde(default, skip_serializing_if = "DiameterStyle::is_inside")]
    pub diameter_style: DiameterStyle,
    #[serde(default, skip_serializing_if = "SpherePrefix::is_none")]
    pub sphere: SpherePrefix,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hole_group: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RectSectionDimension {
    #[serde(default, skip_serializing_if = "DimensionView::is_flat")]
    pub view: DimensionView,
    pub rect_edges: [String; 2],
    pub fraction: f64,
    pub placement: [f64; 2],
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ChamferDimension {
    #[serde(default, skip_serializing_if = "DimensionView::is_flat")]
    pub view: DimensionView,
    pub chamfer_edge: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub omitted: bool,
    pub placement: [f64; 2],
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SlopeDimension {
    #[serde(default, skip_serializing_if = "DimensionView::is_flat")]
    pub view: DimensionView,
    pub slope_edge: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opposite: Option<String>,
    pub format: SlopeFormat,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub direct: bool,
    pub fraction: f64,
    pub placement: [f64; 2],
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum DrawingAnnotation {
    Linear(DrawingDimension),
    Angular(AngularDimension),
    ArcLength(ArcLengthDimension),
    Radius(RadiusDimension),
    Diameter(DiameterDimension),
    RectSection(RectSectionDimension),
    Chamfer(ChamferDimension),
    Slope(SlopeDimension),
}

impl DrawingAnnotation {
    pub fn view(&self) -> DimensionView {
        match self {
            Self::Linear(dimension) => dimension.view,
            Self::Angular(dimension) => dimension.view,
            Self::ArcLength(dimension) => dimension.view,
            Self::Radius(dimension) => dimension.view,
            Self::Diameter(dimension) => dimension.view,
            Self::RectSection(dimension) => dimension.view,
            Self::Chamfer(dimension) => dimension.view,
            Self::Slope(dimension) => dimension.view,
        }
    }

    pub fn placement(&self) -> [f64; 2] {
        match self {
            Self::Linear(dimension) => dimension.placement,
            Self::Angular(dimension) => dimension.placement,
            Self::ArcLength(dimension) => dimension.placement,
            Self::Radius(dimension) => dimension.placement,
            Self::Diameter(dimension) => dimension.placement,
            Self::RectSection(dimension) => dimension.placement,
            Self::Chamfer(dimension) => dimension.placement,
            Self::Slope(dimension) => dimension.placement,
        }
    }

    pub fn set_placement(&mut self, placement: [f64; 2]) {
        match self {
            Self::Linear(dimension) => dimension.placement = placement,
            Self::Angular(dimension) => dimension.placement = placement,
            Self::ArcLength(dimension) => dimension.placement = placement,
            Self::Radius(dimension) => dimension.placement = placement,
            Self::Diameter(dimension) => dimension.placement = placement,
            Self::RectSection(dimension) => dimension.placement = placement,
            Self::Chamfer(dimension) => dimension.placement = placement,
            Self::Slope(dimension) => dimension.placement = placement,
        }
    }

    /// A reference size carries a `*` (GOST 2.307-2011, 4.13, 4.4а).
    pub fn set_reference(&mut self, reference: bool) {
        match self {
            Self::Linear(dimension) => dimension.reference = reference,
            Self::Angular(dimension) => dimension.reference = reference,
            _ => {}
        }
    }
}

struct Hole {
    id: TopoId,
    point: [f64; 2],
    face: Option<TopoId>,
    radius: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HoleGroupKind {
    CircularRow,
    Grid,
}

#[derive(Clone, Debug)]
pub struct HoleGroup {
    pub id: TopoId,
    pub members: Vec<TopoId>,
    pub count: u32,
    pub radius: f64,
    pub pitch_radius: Option<f64>,
    pub face: Option<TopoId>,
    pub kind: HoleGroupKind,
}

#[derive(Clone, Debug)]
pub struct HoleGroupCandidate {
    pub group_id: TopoId,
    pub count: u32,
    pub diameter_mm: f64,
    pub pitch_diameter_mm: Option<f64>,
    pub kind: HoleGroupKind,
    pub members: Vec<TopoId>,
}

#[derive(Clone, Debug)]
pub struct SectionHoleLink {
    pub cylinder_id: TopoId,
    pub parent_view: DimensionView,
    pub parent_circle_id: TopoId,
    pub candidates: Vec<HoleGroupCandidate>,
}

/// Oriented projection of a traceable section cylinder into a section view's local 2D frame.
#[derive(Clone, Debug)]
pub(super) struct SectionCylinderView {
    pub id: TopoId,
    pub rim_circle_ids: Vec<TopoId>,
    pub internal: bool,
    pub through_axis: bool,
    pub axis_origin: Vec2,
    pub axis_dir: Vec2,
    pub radius: f64,
    pub y_span: [f64; 2],
}

pub(super) struct PitchCircle {
    pub circle: ProjectedCircle,
    pub angles: Vec<f64>,
}

#[derive(Default)]
struct HolePatterns {
    rings: BTreeMap<TopoId, PitchCircle>,
    axes: BTreeMap<TopoId, ProjectedStraightEdge>,
    radial: BTreeMap<[u64; 2], f64>,
    counts: BTreeMap<TopoId, u32>,
    groups: BTreeMap<TopoId, HoleGroup>,
    member_groups: BTreeMap<TopoId, Vec<TopoId>>,
    centers: BTreeMap<[u64; 2], Option<usize>>,
    grids: Vec<[Vec<f64>; 2]>,
}

fn hole_group_id(face: Option<TopoId>, kind: HoleGroupKind, index: usize) -> TopoId {
    let mut derived = TopoId::derive(match kind {
        HoleGroupKind::CircularRow => "drawing.hole_group.circular",
        HoleGroupKind::Grid => "drawing.hole_group.grid",
    });
    if let Some(face_id) = face {
        derived = derived.id(face_id);
    }
    derived.index(index as u64).finish()
}

impl HolePatterns {
    // A complete regular polygon has its centroid at the pitch centre.
    // Check every station, including the closing interval, before grouping.
    // Supports multiple concentric circular rows on the same face.
    fn circular_row(&mut self, holes: &[Hole], circles: &[(Vec2, f64)]) {
        use mcadr_ops::within_rounding;
        use std::f64::consts::TAU;
        if holes.len() < 3 {
            return;
        }
        let face = holes[0].face;
        let origin = holes[0].point;
        let center: [f64; 2] = std::array::from_fn(|axis| {
            let sum = holes.iter().fold(0., |sum, h| sum + (h.point[axis] - origin[axis]));
            origin[axis] + sum / holes.len() as f64
        });
        let distance = |[x, y]: [f64; 2]| libm::hypot(x - center[0], y - center[1]);
        let max_radius = holes.iter().map(|h| distance(h.point)).fold(0., f64::max);
        if max_radius == 0. || !max_radius.is_finite() {
            return;
        }
        let mut by_radius: Vec<(f64, Vec<(f64, &Hole)>)> = Vec::new();
        for h in holes {
            let r = distance(h.point);
            // Exclude a hole located at the center of the pattern (e.g. axial bore).
            if within_rounding(r, max_radius) {
                continue;
            }
            let angle = libm::atan2(h.point[1] - center[1], h.point[0] - center[0]);
            if let Some((_, members)) = by_radius.iter_mut().find(|(ring_r, _)| within_rounding(r - *ring_r, (*ring_r).max(r))) {
                members.push((angle, h));
            } else {
                by_radius.push((r, vec![(angle, h)]));
            }
        }
        by_radius.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
        let concentric = circles.iter().filter(|(p, _)| within_rounding(distance((*p).into()), max_radius)).max_by(|a, b| a.1.total_cmp(&b.1));
        let mut ring_index = 0usize;
        for (radius, mut members) in by_radius {
            let n = members.len();
            if n < 3 {
                continue;
            }
            // Prefer a 2x2 grid for an axis-aligned square without a concentric contour.
            if n == 4 && (0..2).all(|i| members.iter().filter(|(_, h)| h.point[i] == members[0].1.point[i]).count() == 2) && concentric.is_none() {
                continue;
            }
            members.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
            let pitch = TAU / n as f64;
            if members.iter().enumerate().any(|(i, (angle, _))| !within_rounding((members[(i + 1) % n].0 - angle).rem_euclid(TAU) - pitch, TAU)) {
                continue;
            }
            let min = members.iter().map(|(_, h)| h.radius).fold(f64::INFINITY, f64::min);
            let equal = members.iter().all(|(_, h)| within_rounding(h.radius - min, min));
            let Ok(count) = u32::try_from(n) else { continue };
            let mut ids = Vec::with_capacity(n);
            let mut angles = Vec::with_capacity(n);
            for (angle, h) in members {
                if equal {
                    self.counts.insert(h.id, count);
                }
                self.radial.insert(h.point.map(coordinate_key), angle);
                let ray = TopoId::derive("drawing.pitch_radius").id(h.id).finish();
                let visible = [-1., 1.].map(|sign| {
                    Vec2::new(
                        h.point[0] + sign * h.radius * (h.point[0] - center[0]) / radius,
                        h.point[1] + sign * h.radius * (h.point[1] - center[1]) / radius,
                    )
                });
                self.axes.insert(ray, ProjectedStraightEdge { endpoints: [center.into(), h.point.into()], visible: vec![visible] });
                ids.push(h.id);
                angles.push(angle);
            }
            ids.sort_unstable();
            if equal {
                let group_id = hole_group_id(face, HoleGroupKind::CircularRow, ring_index);
                for &member in &ids {
                    self.member_groups.entry(member).or_default().push(group_id);
                }
                self.groups.insert(
                    group_id,
                    HoleGroup {
                        id: group_id,
                        members: ids.clone(),
                        count,
                        radius: min,
                        pitch_radius: Some(radius),
                        face,
                        kind: HoleGroupKind::CircularRow,
                    },
                );
                ring_index += 1;
            }
            let id = ids.into_iter().fold(TopoId::derive("drawing.pitch_circle"), |key, id| key.id(id)).finish();
            let circle = ProjectedCircle { center: center.into(), radius, visible: Vec::new() };
            if let Some(&(origin, r)) = concentric {
                for (axis, dir) in [(0, Vec2::new(r, 0.)), (1, Vec2::new(0., r))] {
                    let key = TopoId::derive("drawing.pitch_axis").id(id).index(axis).finish();
                    let ends = [-1., 1.].map(|sign| Vec2::new(origin.x + sign * dir.x, origin.y + sign * dir.y));
                    self.axes.insert(key, ProjectedStraightEdge { endpoints: ends, visible: vec![ends] });
                }
            }
            self.rings.insert(id, PitchCircle { circle, angles });
        }
    }

    // A full Cartesian product is required. A missing or displaced cell must
    // never be inferred from its neighbours or from the original feature.
    fn detect(holes: impl Iterator<Item = (Option<TopoId>, TopoId, Vec2, f64)>, circles: &[(Vec2, f64)]) -> Self {
        // Reconstructed arcs can differ in their last bits (D229). Compare
        // against the smallest radius, never chain through intermediate sizes.
        let mut candidates: Vec<_> = holes
            .map(|(face, id, center, radius)| {
                let point = [center.x, center.y].map(|v| if v == 0.0 { 0.0 } else { v });
                Hole { id, point, face, radius }
            })
            .collect();
        candidates.sort_unstable_by(|a, b| a.face.cmp(&b.face).then(a.radius.total_cmp(&b.radius)).then(a.id.cmp(&b.id)));
        let mut result = Self::default();
        for face in candidates.chunk_by(|a, b| a.face == b.face) {
            result.circular_row(face, circles);
        }
        candidates.retain(|h| !result.radial.contains_key(&h.point.map(coordinate_key)));
        let mut remaining = candidates.as_mut_slice();
        while let Some(&Hole { face, radius, .. }) = remaining.first() {
            let n = 1 + remaining[1..].iter().take_while(|h| h.face == face && mcadr_ops::within_rounding(h.radius - radius, radius)).count();
            let (holes, rest) = remaining.split_at_mut(n);
            remaining = rest;
            if holes.len() < 4 {
                continue;
            }
            holes.sort_unstable_by(|a, b| a.point[0].total_cmp(&b.point[0]).then(a.point[1].total_cmp(&b.point[1])));
            if holes.windows(2).any(|w| w[0].point == w[1].point) {
                continue;
            }
            let axes: [Vec<_>; 2] = std::array::from_fn(|i| {
                let mut values: Vec<_> = holes.iter().map(|h| h.point[i]).collect();
                if i == 1 {
                    values.sort_unstable_by(f64::total_cmp);
                }
                values.dedup();
                values
            });
            if axes[0].len().checked_mul(axes[1].len()) != Some(holes.len())
                || axes.iter().any(|axis| axis.len() < 2 || axis.windows(2).any(|w| w[1] - w[0] != axis[1] - axis[0]))
            {
                continue;
            }
            let Ok(count) = u32::try_from(holes.len()) else { continue };
            let mut member_ids: Vec<TopoId> = holes.iter().map(|h| h.id).collect();
            member_ids.sort_unstable();
            let grid_idx = result.grids.len();
            let group_id = hole_group_id(face, HoleGroupKind::Grid, grid_idx);
            for &Hole { id, point, .. } in holes.iter() {
                result.counts.insert(id, count);
                result.member_groups.entry(id).or_default().push(group_id);
                result.centers.entry(point.map(coordinate_key)).and_modify(|entry| *entry = None).or_insert(Some(grid_idx));
            }
            result.groups.insert(
                group_id,
                HoleGroup { id: group_id, members: member_ids, count, radius, pitch_radius: None, face, kind: HoleGroupKind::Grid },
            );
            result.grids.push(axes);
        }
        result
    }

    fn pitch(&self, [a, b]: [[f64; 2]; 2], direction: LinearDirection) -> Option<(usize, f64)> {
        let axis = match direction {
            LinearDirection::Horizontal => 0,
            LinearDirection::Vertical => 1,
            LinearDirection::Aligned => return None,
        };
        let grid = |p: [f64; 2]| self.centers.get(&p.map(coordinate_key)).copied().flatten();
        let index = grid(a)?;
        if index != grid(b)? || a[1 - axis] != b[1 - axis] {
            return None;
        }
        let values = &self.grids[index][axis];
        let last = values.len() - 1;
        (last > 1 && a[axis].min(b[axis]) == values[0] && a[axis].max(b[axis]) == values[last]).then(|| (last, values[1] - values[0]))
    }
}

pub(super) fn clip_segment_to_circle(a: Vec2, b: Vec2, center: Vec2, radius: f64) -> Option<[Vec2; 2]> {
    if !(radius.is_finite() && radius > 0.0) {
        return None;
    }
    let dx = b.x - a.x;
    let dy = b.y - a.y;
    let fx = a.x - center.x;
    let fy = a.y - center.y;
    let aa = dx * dx + dy * dy;
    let r2 = radius * radius;
    if aa == 0.0 {
        return (fx * fx + fy * fy <= r2).then_some([a, b]);
    }
    let bb = 2.0 * (fx * dx + fy * dy);
    let cc = fx * fx + fy * fy - r2;
    let disc = bb * bb - 4.0 * aa * cc;
    if disc < 0.0 {
        return None;
    }
    let sqrt_d = libm::sqrt(disc);
    let t0 = ((-bb - sqrt_d) / (2.0 * aa)).max(0.0);
    let t1 = ((-bb + sqrt_d) / (2.0 * aa)).min(1.0);
    if t1 <= t0 {
        return None;
    }
    let p0 = if t0 == 0.0 { a } else { Vec2::new(a.x + dx * t0, a.y + dy * t0) };
    let p1 = if t1 == 1.0 { b } else { Vec2::new(a.x + dx * t1, a.y + dy * t1) };
    (p0 != p1).then_some([p0, p1])
}

#[cfg(test)]
mod hole_pattern_tests {
    use super::*;

    #[test]
    fn a_square_grid_needs_a_concentric_contour_to_be_a_circular_row() {
        let holes = [[1., 1.], [-1., 1.], [-1., -1.], [1., -1.]].map(|p| {
            let id = TopoId::derive("test.hole").index(f64::to_bits(p[0])).index(f64::to_bits(p[1])).finish();
            (None, id, Vec2::from(p), 0.1)
        });
        let grid = HolePatterns::detect(holes.into_iter(), &[]);
        assert_eq!(grid.grids.len(), 1);
        assert!(grid.rings.is_empty());
        let circular = HolePatterns::detect(holes.into_iter(), &[(Vec2::default(), 3.)]);
        assert_eq!(circular.rings.len(), 1);
        assert!(circular.grids.is_empty());
    }

    #[test]
    fn concentric_hole_rows_and_different_faces_stay_distinct() {
        use std::f64::consts::TAU;
        let face_a = TopoId::derive("face.a").finish();
        let face_b = TopoId::derive("face.b").finish();
        let mut holes = Vec::new();
        // Inner ring: 6 holes of diameter 10 on R = 15 (face A).
        for k in 0..6 {
            let (s, c) = libm::sincos(k as f64 * TAU / 6.0);
            let id = TopoId::derive("inner").index(k).finish();
            holes.push((Some(face_a), id, Vec2::new(15.0 * c, 15.0 * s), 5.0));
        }
        // Outer ring: 8 holes of diameter 10 on R = 24 (face A).
        for k in 0..8 {
            let (s, c) = libm::sincos(k as f64 * TAU / 8.0);
            let id = TopoId::derive("outer").index(k).finish();
            holes.push((Some(face_a), id, Vec2::new(24.0 * c, 24.0 * s), 5.0));
        }
        // Separate ring on face B: 4 holes of diameter 10 on R = 24.
        for k in 0..4 {
            let (s, c) = libm::sincos(k as f64 * TAU / 4.0);
            let id = TopoId::derive("face_b").index(k).finish();
            holes.push((Some(face_b), id, Vec2::new(24.0 * c, 24.0 * s), 5.0));
        }
        let patterns = HolePatterns::detect(holes.into_iter(), &[]);
        assert_eq!(patterns.groups.len(), 3);
        let inner_id = TopoId::derive("inner").index(0).finish();
        let outer_id = TopoId::derive("outer").index(0).finish();
        let face_b_id = TopoId::derive("face_b").index(0).finish();
        assert_eq!(patterns.counts.get(&inner_id), Some(&6));
        assert_eq!(patterns.counts.get(&outer_id), Some(&8));
        assert_eq!(patterns.counts.get(&face_b_id), Some(&4));
        assert_ne!(patterns.member_groups[&inner_id], patterns.member_groups[&outer_id]);
        assert_ne!(patterns.member_groups[&outer_id], patterns.member_groups[&face_b_id]);
    }
}

// Instances of one projection share model-space references and visible fragments.
#[derive(Default)]
pub(super) struct ProjectionTargets {
    targets: BTreeMap<(TopoId, AnchorKind), [[f64; 2]; 2]>,
    straight_edges: BTreeMap<TopoId, ProjectedStraightEdge>,
    arcs: BTreeMap<TopoId, ProjectedArc>,
    circles: Vec<(Vec2, f64)>,
    hole_patterns: HolePatterns,
    projected_circles: BTreeMap<TopoId, ProjectedCircle>,
    cylinders: BTreeMap<TopoId, ProjectedCylinder>,
    spheres: BTreeSet<TopoId>,
    corners: BTreeMap<TopoId, [Vec2; 2]>,
    small_fillet_corners: BTreeMap<TopoId, Vec2>,
    section_hole_links: BTreeMap<TopoId, SectionHoleLink>,
}

impl ProjectionTargets {
    /// Clip visible geometry and selectable anchors to a circular region in model coordinates.
    /// Underlying geometric definitions (`endpoints`, `center`, `radius`, `axis_origin`, `axis_dir`)
    /// stay unclipped so nominal dimensions remain exact at any scale.
    pub(super) fn clipped_to_circle(&self, center: Vec2, radius: f64) -> Self {
        let inside = |p: [f64; 2]| libm::hypot(p[0] - center.x, p[1] - center.y) <= radius;
        let inside_v = |p: Vec2| libm::hypot(p.x - center.x, p.y - center.y) <= radius;
        let clip_list =
            |segs: &[[Vec2; 2]]| -> Vec<[Vec2; 2]> { segs.iter().filter_map(|&[a, b]| clip_segment_to_circle(a, b, center, radius)).collect() };
        let mut straight_edges = BTreeMap::new();
        for (&id, edge) in &self.straight_edges {
            let visible = clip_list(&edge.visible);
            if !visible.is_empty() {
                straight_edges.insert(id, ProjectedStraightEdge { endpoints: edge.endpoints, visible });
            }
        }
        let mut arcs = BTreeMap::new();
        for (&id, arc) in &self.arcs {
            let visible = clip_list(&arc.visible);
            if !visible.is_empty() {
                arcs.insert(id, ProjectedArc { center: arc.center, radius: arc.radius, start: arc.start, sweep: arc.sweep, visible });
            }
        }
        let mut projected_circles = BTreeMap::new();
        for (&id, circle) in &self.projected_circles {
            let visible = clip_list(&circle.visible);
            if !visible.is_empty() || inside_v(circle.center) {
                projected_circles.insert(id, ProjectedCircle { center: circle.center, radius: circle.radius, visible });
            }
        }
        let mut cylinders = BTreeMap::new();
        for (&id, cyl) in &self.cylinders {
            let s0 = clip_list(&cyl.visible_sides[0]);
            let s1 = clip_list(&cyl.visible_sides[1]);
            if !s0.is_empty() || !s1.is_empty() {
                cylinders.insert(
                    id,
                    ProjectedCylinder { axis_origin: cyl.axis_origin, axis_dir: cyl.axis_dir, radius: cyl.radius, visible_sides: [s0, s1] },
                );
            }
        }
        let mut targets = BTreeMap::new();
        for (&(id, kind), &pts) in &self.targets {
            let keep = match kind {
                AnchorKind::Edge | AnchorKind::Bend => clip_segment_to_circle(Vec2::from(pts[0]), Vec2::from(pts[1]), center, radius).is_some(),
                _ => inside(pts[0]),
            };
            if keep {
                targets.insert((id, kind), pts);
            }
        }
        let corners = self.corners.iter().filter(|(_, pts)| inside_v(pts[0]) || inside_v(pts[1])).map(|(&id, &pts)| (id, pts)).collect();
        let small_fillet_corners = self.small_fillet_corners.iter().filter(|(_, p)| inside_v(**p)).map(|(&id, &p)| (id, p)).collect();
        let circles = self.circles.iter().copied().filter(|(c, _)| inside_v(*c)).collect();
        let spheres = self.spheres.iter().copied().filter(|id| projected_circles.contains_key(id) || arcs.contains_key(id)).collect();
        let section_hole_links =
            self.section_hole_links.iter().filter(|(id, _)| cylinders.contains_key(id)).map(|(&id, l)| (id, l.clone())).collect();
        Self {
            targets,
            straight_edges,
            arcs,
            circles,
            hole_patterns: HolePatterns::default(),
            projected_circles,
            cylinders,
            spheres,
            corners,
            small_fillet_corners,
            section_hole_links,
        }
    }

    /// Rough retained size of the dynamic target tables and visible fragments for cache limits.
    pub(super) fn estimated_bytes(&self) -> usize {
        let line = std::mem::size_of::<[Vec2; 2]>();
        let edge_bytes = |edge: &ProjectedStraightEdge| std::mem::size_of::<ProjectedStraightEdge>() + edge.visible.len() * line;
        let circle_bytes = |circle: &ProjectedCircle| std::mem::size_of::<ProjectedCircle>() + circle.visible.len() * line;
        let arc_bytes = |arc: &ProjectedArc| std::mem::size_of::<ProjectedArc>() + arc.visible.len() * line;
        let cylinder_bytes = |cylinder: &ProjectedCylinder| {
            std::mem::size_of::<ProjectedCylinder>() + cylinder.visible_sides.iter().map(|side| side.len() * line).sum::<usize>()
        };
        let mut bytes = std::mem::size_of::<Self>() + 128;
        bytes += self.targets.len() * (std::mem::size_of::<(TopoId, AnchorKind)>() + std::mem::size_of::<[[f64; 2]; 2]>() + 32);
        bytes += self.straight_edges.values().map(|edge| edge_bytes(edge) + std::mem::size_of::<TopoId>() + 32).sum::<usize>();
        bytes += self.arcs.values().map(|arc| arc_bytes(arc) + std::mem::size_of::<TopoId>() + 32).sum::<usize>();
        bytes += self.circles.len() * std::mem::size_of::<(Vec2, f64)>();
        bytes += self.projected_circles.values().map(|circle| circle_bytes(circle) + std::mem::size_of::<TopoId>() + 32).sum::<usize>();
        bytes += self.cylinders.values().map(|cylinder| cylinder_bytes(cylinder) + std::mem::size_of::<TopoId>() + 32).sum::<usize>();
        bytes += self.spheres.len() * (std::mem::size_of::<TopoId>() + 16);
        bytes += self.corners.len() * (std::mem::size_of::<TopoId>() + std::mem::size_of::<[Vec2; 2]>() + 32);
        bytes += self.small_fillet_corners.len() * (std::mem::size_of::<TopoId>() + std::mem::size_of::<Vec2>() + 32);
        bytes += self.hole_patterns.rings.len() * (std::mem::size_of::<TopoId>() + std::mem::size_of::<PitchCircle>() + 32)
            + self.hole_patterns.rings.values().map(|ring| ring.angles.len() * std::mem::size_of::<f64>()).sum::<usize>();
        bytes += self.hole_patterns.axes.values().map(|edge| edge_bytes(edge) + std::mem::size_of::<TopoId>() + 32).sum::<usize>();
        bytes += self.hole_patterns.radial.len() * (std::mem::size_of::<[u64; 2]>() + std::mem::size_of::<f64>() + 32);
        bytes += self.hole_patterns.counts.len() * (std::mem::size_of::<TopoId>() + std::mem::size_of::<u32>() + 32);
        bytes += self.hole_patterns.centers.len() * (std::mem::size_of::<[u64; 2]>() + std::mem::size_of::<Option<usize>>() + 32);
        bytes += self.hole_patterns.grids.len() * std::mem::size_of::<[Vec<f64>; 2]>()
            + self
                .hole_patterns
                .grids
                .iter()
                .map(|grid| grid.iter().map(|axis| axis.len() * std::mem::size_of::<f64>()).sum::<usize>())
                .sum::<usize>();
        bytes
    }
}

/// Selectable points and straight bend axes. Positions are in model or blank millimetres.
#[derive(Clone)]
pub struct DimensionGeometry {
    data: std::sync::Arc<ProjectionTargets>,
    // A known asymmetric cut must not regain a 45° label from its projection.
    chamfer_legs: BTreeMap<TopoId, Option<f64>>,
    transform: super::ViewTransform,
    pub(super) style: DimensionStyle,
    pub(super) leaders: LeaderStyle,
    dim_line: ResolvedLayer,
    arrow: ResolvedLayer,
    ext_line: ResolvedLayer,
    centerline: ResolvedLayer,
    text_style: TextStyle,
}

impl DimensionGeometry {
    pub(super) fn flat(flat: &Flat, transform: super::ViewTransform, template: &StandardTemplate, text_style: TextStyle) -> Self {
        let mut targets = BTreeMap::new();
        let mut corners = BTreeMap::new();
        let mut small_fillet_corners = BTreeMap::new();
        let mut arcs = BTreeMap::new();
        let mut circles = Vec::new();
        let mut projected_circles = BTreeMap::new();
        let mut insert = |id, kind, points| {
            // An ambiguous topology reference cannot be picked or silently rebound.
            targets.entry((id, kind)).and_modify(|points| *points = None).or_insert(Some(points));
        };
        for (&id, piece) in flat.ids.iter().zip(&flat.pieces) {
            match *piece {
                FlatPiece::Line(start, end) => {
                    insert(id, AnchorKind::Start, [start.into(); 2]);
                    insert(id, AnchorKind::End, [end.into(); 2]);
                }
                FlatPiece::Arc { center, radius, start, end } => {
                    insert(id, AnchorKind::Center, [center.into(); 2]);
                    let sweep = (end - start).rem_euclid(std::f64::consts::TAU);
                    let arc = ProjectedArc { center, radius, start, sweep, visible: Vec::new() };
                    arcs.entry(id).and_modify(|arc| *arc = None).or_insert(Some(arc));
                }
                FlatPiece::Circle { center, radius } => {
                    insert(id, AnchorKind::Center, [center.into(); 2]);
                    circles.push((center, radius));
                    projected_circles.insert(id, ProjectedCircle { center, radius, visible: Vec::new() });
                }
                _ => {}
            }
            for (kind, point) in TANGENCIES.into_iter().zip(piece.circular_extrema()) {
                if let Some(point) = point {
                    insert(id, kind, [point.into(); 2]);
                }
            }
        }
        let outer = flat.outer.clone();
        for (index, ends) in outer.clone().zip(&flat.ends) {
            if outer.len() < 3 || !matches!(flat.pieces[index], FlatPiece::Arc { .. }) {
                continue;
            }
            let before = if index == outer.start { outer.end - 1 } else { index - 1 };
            let after = if index + 1 == outer.end { outer.start } else { index + 1 };
            let side = |i| {
                let FlatPiece::Line(a, b) = flat.pieces[i] else { return None };
                match (ends.contains(&a), ends.contains(&b)) {
                    (false, true) => Some([a, b]),
                    (true, false) => Some([b, a]),
                    _ => None,
                }
            };
            if let (Some(a), Some(b)) = (side(before), side(after))
                && let Some((point, ends)) = rounded_corner([a, b])
            {
                let arc_id = flat.ids[index];
                let id = corner_id(arc_id, [flat.ids[before], flat.ids[after]]);
                insert(id, AnchorKind::RoundedCorner, [point.into(); 2]);
                corners.insert(id, ends);
                if let FlatPiece::Arc { radius, .. } = flat.pieces[index]
                    && radius <= 1.0
                {
                    small_fillet_corners.insert(arc_id, point);
                }
            }
        }
        for bend in &flat.bend_centers {
            insert(bend.face, AnchorKind::Bend, bend.ends.map(Into::into));
        }
        for (index, piece) in flat.bend_curves.iter().enumerate() {
            if let (Some(id), FlatPiece::Line(start, end)) = (flat.bend_curve_id(index), piece) {
                insert(id, AnchorKind::Bend, [(*start).into(), (*end).into()]);
            }
        }
        let targets: BTreeMap<_, _> = targets.into_iter().filter_map(|(key, points)| Some((key, points?))).collect();
        let straight_edges = targets
            .iter()
            .filter_map(|(&(id, kind), &[from, to])| {
                let ends = match kind {
                    AnchorKind::Start => [from, targets.get(&(id, AnchorKind::End))?[0]],
                    AnchorKind::Bend => [from, to],
                    _ => return None,
                };
                (ends[0] != ends[1]).then(|| {
                    let endpoints = ends.map(Vec2::from);
                    (id, ProjectedStraightEdge { endpoints, visible: vec![endpoints] })
                })
            })
            .collect();
        Self {
            chamfer_legs: BTreeMap::new(),
            data: std::sync::Arc::new(ProjectionTargets {
                targets,
                straight_edges,
                arcs: arcs.into_iter().filter_map(|(id, arc)| Some((id, arc?))).collect(),
                hole_patterns: HolePatterns::detect(
                    flat.pieces.iter().enumerate().filter_map(|(i, piece)| {
                        let FlatPiece::Circle { center, radius } = *piece else { return None };
                        (!flat.outer.contains(&i)).then(|| (None, flat.ids[i], center, radius))
                    }),
                    &circles,
                ),
                circles,
                projected_circles,
                cylinders: BTreeMap::new(),
                spheres: BTreeSet::new(),
                corners,
                small_fillet_corners,
                section_hole_links: BTreeMap::new(),
            }),
            transform,
            style: template.dimensions,
            leaders: template.leaders,
            dim_line: template.resolved_layer(DrawingElement::DimensionLine),
            arrow: template.resolved_layer(DrawingElement::DimensionArrow),
            ext_line: template.resolved_layer(DrawingElement::ExtensionLine),
            centerline: template.resolved_layer(DrawingElement::Centerline),
            text_style: TextStyle { bold: template.dimensions.bold, ..text_style },
        }
    }

    pub(super) fn projection_targets(projection: &mut OrthographicProjection) -> std::sync::Arc<ProjectionTargets> {
        let mut straight_edges = std::mem::take(&mut projection.straight_edges);
        straight_edges.extend(std::mem::take(&mut projection.outline_edges));
        let line_ends: BTreeSet<[u64; 2]> =
            straight_edges.values().flat_map(|edge| edge.endpoints).map(|point| [coordinate_key(point.x), coordinate_key(point.y)]).collect();
        let mut targets: BTreeMap<(TopoId, AnchorKind), [[f64; 2]; 2]> = projection
            .vertices
            .iter()
            .filter(|(_, point)| line_ends.contains(&[coordinate_key(point.x), coordinate_key(point.y)]))
            .map(|(&id, &point)| ((id, AnchorKind::Vertex), [point.into(); 2]))
            .chain(projection.arc_centers.iter().map(|(&id, &point)| ((id, AnchorKind::Center), [point.into(); 2])))
            .collect();
        for (&id, points) in &projection.arc_tangencies {
            for (kind, point) in TANGENCIES.into_iter().zip(*points) {
                if let Some(point) = point {
                    targets.insert((id, kind), [point.into(); 2]);
                }
            }
        }
        let mut corners = BTreeMap::new();
        let mut small_fillet_corners = BTreeMap::new();
        for (&id, &sides) in &projection.rounded_sides {
            if let Some((point, ends)) = rounded_corner(sides.map(|(_, points)| points)) {
                let corner = corner_id(id, sides.map(|(side, _)| side));
                targets.insert((corner, AnchorKind::RoundedCorner), [point.into(); 2]);
                corners.insert(corner, ends);
                if projection.arcs.get(&id).is_some_and(|arc| arc.radius <= 1.0) {
                    small_fillet_corners.insert(id, point);
                }
            }
        }
        let mut vertex_points: BTreeSet<[u64; 2]> = targets
            .iter()
            .filter(|((_, kind), _)| *kind == AnchorKind::Vertex)
            .map(|(_, [point, _])| [coordinate_key(point[0]), coordinate_key(point[1])])
            .collect();
        let mut add_line = |id: TopoId, [start, end]: [Vec2; 2]| {
            let middle = Vec2::new((start.x + end.x) * 0.5, (start.y + end.y) * 0.5);
            targets.entry((id, AnchorKind::Start)).or_insert([start.into(); 2]);
            targets.entry((id, AnchorKind::End)).or_insert([end.into(); 2]);
            targets.entry((id, AnchorKind::Edge)).or_insert([start.into(), end.into()]);
            targets.entry((id, AnchorKind::Middle)).or_insert([middle.into(); 2]);
            for (index, point) in [start, end].into_iter().enumerate() {
                let key = [coordinate_key(point.x), coordinate_key(point.y)];
                if vertex_points.insert(key) {
                    let vertex = TopoId::derive("drawing.vertex").id(id).index(index as u64).finish();
                    targets.insert((vertex, AnchorKind::Vertex), [point.into(); 2]);
                }
            }
        };
        for (&id, edge) in &straight_edges {
            add_line(id, edge.endpoints);
        }
        let hole_patterns = HolePatterns::detect(
            projection.hole_faces.iter().map(|(&id, &face)| {
                let circle = &projection.projected_circles[&id];
                (Some(face), id, circle.center, circle.radius)
            }),
            &projection.circles,
        );
        for (&id, axis) in &hole_patterns.axes {
            add_line(id, axis.endpoints);
        }
        for (&id, circle) in &projection.projected_circles {
            targets.entry((id, AnchorKind::Center)).or_insert([circle.center.into(); 2]);
            let cardinals = [
                (AnchorKind::TangentLeft, Vec2::new(circle.center.x - circle.radius, circle.center.y)),
                (AnchorKind::TangentRight, Vec2::new(circle.center.x + circle.radius, circle.center.y)),
                (AnchorKind::TangentBottom, Vec2::new(circle.center.x, circle.center.y - circle.radius)),
                (AnchorKind::TangentTop, Vec2::new(circle.center.x, circle.center.y + circle.radius)),
            ];
            for (kind, point) in cardinals {
                targets.entry((id, kind)).or_insert([point.into(); 2]);
            }
        }
        std::sync::Arc::new(ProjectionTargets {
            targets,
            straight_edges,
            arcs: std::mem::take(&mut projection.arcs),
            circles: projection.circles.clone(),
            hole_patterns,
            projected_circles: std::mem::take(&mut projection.projected_circles),
            cylinders: std::mem::take(&mut projection.cylinders),
            spheres: std::mem::take(&mut projection.spheres),
            corners,
            small_fillet_corners,
            section_hole_links: BTreeMap::new(),
        })
    }

    pub(super) fn section(
        cylinders_in: &[SectionCylinderView],
        parent_view: Option<(DimensionView, &DimensionGeometry)>,
        transform: super::ViewTransform,
        template: &StandardTemplate,
        text_style: TextStyle,
    ) -> Self {
        let mut cylinders = BTreeMap::new();
        let mut section_hole_links = BTreeMap::new();
        for cyl in cylinders_in {
            if !cyl.through_axis || !cyl.radius.is_finite() || cyl.radius <= 0.0 {
                continue;
            }
            let axis_dir = cyl.axis_dir;
            let normal = Vec2::new(-axis_dir.y, axis_dir.x);
            let side_for = |sign: f64| {
                let p0 = Vec2::new(
                    cyl.axis_origin.x + axis_dir.x * cyl.y_span[0] + normal.x * sign * cyl.radius,
                    cyl.axis_origin.y + axis_dir.y * cyl.y_span[0] + normal.y * sign * cyl.radius,
                );
                let p1 = Vec2::new(
                    cyl.axis_origin.x + axis_dir.x * cyl.y_span[1] + normal.x * sign * cyl.radius,
                    cyl.axis_origin.y + axis_dir.y * cyl.y_span[1] + normal.y * sign * cyl.radius,
                );
                vec![[p0, p1]]
            };
            cylinders.insert(
                cyl.id,
                ProjectedCylinder { axis_origin: cyl.axis_origin, axis_dir, radius: cyl.radius, visible_sides: [side_for(-1.0), side_for(1.0)] },
            );
            if cyl.internal
                && let Some((parent_key, parent_geom)) = parent_view
            {
                let mut found: Option<(TopoId, Vec<HoleGroupCandidate>)> = None;
                for &rim_id in &cyl.rim_circle_ids {
                    if parent_geom.data.projected_circles.contains_key(&rim_id) {
                        let candidates = parent_geom.hole_group_candidates_for_circle(rim_id);
                        if !candidates.is_empty() {
                            found = Some((rim_id, candidates));
                            break;
                        }
                    }
                }
                if let Some((parent_circle_id, candidates)) = found {
                    section_hole_links.insert(cyl.id, SectionHoleLink { cylinder_id: cyl.id, parent_view: parent_key, parent_circle_id, candidates });
                }
            }
        }
        Self {
            chamfer_legs: BTreeMap::new(),
            data: std::sync::Arc::new(ProjectionTargets { cylinders, section_hole_links, ..Default::default() }),
            transform,
            style: template.dimensions,
            leaders: template.leaders,
            dim_line: template.resolved_layer(DrawingElement::DimensionLine),
            arrow: template.resolved_layer(DrawingElement::DimensionArrow),
            ext_line: template.resolved_layer(DrawingElement::ExtensionLine),
            centerline: template.resolved_layer(DrawingElement::Centerline),
            text_style: TextStyle { bold: template.dimensions.bold, ..text_style },
        }
    }

    pub fn section_hole_link(&self, cylinder_id: TopoId) -> Option<&SectionHoleLink> {
        self.data.section_hole_links.get(&cylinder_id)
    }

    pub fn hole_group_candidates_for_circle(&self, circle_id: TopoId) -> Vec<HoleGroupCandidate> {
        let Some(group_ids) = self.data.hole_patterns.member_groups.get(&circle_id) else {
            return Vec::new();
        };
        group_ids
            .iter()
            .filter_map(|group_id| {
                let group = self.data.hole_patterns.groups.get(group_id)?;
                Some(HoleGroupCandidate {
                    group_id: group.id,
                    count: group.count,
                    diameter_mm: group.radius * 2.0,
                    pitch_diameter_mm: group.pitch_radius.map(|r| r * 2.0),
                    kind: group.kind,
                    members: group.members.clone(),
                })
            })
            .collect()
    }

    /// Paper-space circle geometry for highlighting a hole on its parent view.
    pub fn projected_circle_paper(&self, id: TopoId) -> Option<Geometry> {
        let circle = self.data.projected_circles.get(&id)?;
        Some(Geometry::Arc {
            center: self.transform.paper(circle.center.into()),
            radius_mm: circle.radius / self.transform.scale,
            start_rad: 0.0,
            sweep_rad: std::f64::consts::TAU,
        })
    }

    pub(super) fn orthographic(
        data: std::sync::Arc<ProjectionTargets>,
        transform: super::ViewTransform,
        template: &StandardTemplate,
        text_style: TextStyle,
    ) -> Self {
        Self {
            chamfer_legs: BTreeMap::new(),
            data,
            transform,
            style: template.dimensions,
            leaders: template.leaders,
            dim_line: template.resolved_layer(DrawingElement::DimensionLine),
            arrow: template.resolved_layer(DrawingElement::DimensionArrow),
            ext_line: template.resolved_layer(DrawingElement::ExtensionLine),
            centerline: template.resolved_layer(DrawingElement::Centerline),
            text_style: TextStyle { bold: template.dimensions.bold, ..text_style },
        }
    }

    pub(super) fn clipped_to_circle(&self, center: Vec2, radius: f64, transform: super::ViewTransform) -> Self {
        Self {
            data: std::sync::Arc::new(self.data.clipped_to_circle(center, radius)),
            chamfer_legs: self.chamfer_legs.clone(),
            transform,
            style: self.style,
            leaders: self.leaders,
            dim_line: self.dim_line,
            arrow: self.arrow,
            ext_line: self.ext_line,
            centerline: self.centerline,
            text_style: self.text_style.clone(),
        }
    }

    pub fn text_style(&self) -> &TextStyle {
        &self.text_style
    }

    pub(super) fn width_mm(&self) -> f64 {
        self.dim_line.width_mm
    }

    pub(super) fn centerline(&self) -> ResolvedLayer {
        self.centerline
    }

    fn apply_dimension_layers(&self, strokes: &mut [Stroke<'static>]) {
        for stroke in strokes {
            let layer = match stroke.element {
                DrawingElement::ExtensionLine => self.ext_line,
                DrawingElement::DimensionArrow => self.arrow,
                DrawingElement::DimensionLine => self.dim_line,
                _ => continue,
            };
            if !stroke.round_caps && !matches!(stroke.geometry, Geometry::Triangle { .. }) {
                stroke.width_mm = layer.width_mm;
                stroke.dash_mm = layer.dash_mm;
            }
        }
    }

    pub(super) fn hole_centers<'a>(&'a self, faces: &'a BTreeMap<TopoId, TopoId>) -> impl Iterator<Item = (Option<TopoId>, Vec2)> + 'a {
        faces.iter().map(|(id, &face)| (Some(face), self.data.projected_circles[id].center))
    }

    pub(super) fn rings(&self) -> impl Iterator<Item = &PitchCircle> {
        self.data.hole_patterns.rings.values()
    }

    pub(super) fn radial_angle(&self, key: &[u64; 2]) -> Option<f64> {
        self.data.hole_patterns.radial.get(key).copied()
    }

    pub(super) fn circles(&self) -> &[(Vec2, f64)] {
        &self.data.circles
    }

    pub(super) fn circle_radius_at(&self, point: [f64; 2]) -> Option<f64> {
        self.data.circles.iter().find_map(|&(center, radius)| (self.transform.paper(center.into()) == point).then_some(radius))
    }

    pub(super) fn grid_pitch(&self, d: &DrawingDimension) -> Option<(usize, f64)> {
        if d.square || d.from_zero || d.anchors.iter().any(|a| a.kind != AnchorKind::Center) {
            return None;
        }
        self.data.hole_patterns.pitch([self.anchor_point(&d.anchors[0])?, self.anchor_point(&d.anchors[1])?], d.direction)
    }

    pub(super) fn layout_lines(
        &self,
        pitch: Option<(usize, f64)>,
        line: &DimensionLine,
        ends: [DimensionEnd; 2],
        face: &FontFace,
        strokes: &mut Vec<Stroke<'static>>,
    ) -> DimensionLayout {
        let start = strokes.len();
        let layout = if let Some((count, step)) = pitch {
            let prefix = format!("{count}×{}=", self.style.format_length(step));
            line.layout_with_prefix(&prefix, ends, self.style, self.dim_line.width_mm, &self.text_style, face, strokes)
        } else {
            line.layout(ends, self.style, self.dim_line.width_mm, &self.text_style, face, strokes)
        };
        self.apply_dimension_layers(&mut strokes[start..]);
        layout
    }

    pub(super) fn layout_angle(&self, line: &AngularLine, face: &FontFace, strokes: &mut Vec<Stroke<'static>>) -> DimensionLayout {
        let start = strokes.len();
        let layout = line.layout(self.style, self.dim_line.width_mm, &self.text_style, face, strokes);
        self.apply_dimension_layers(&mut strokes[start..]);
        layout
    }

    pub(super) fn layout_arc_length(&self, line: &ArcLengthLine, face: &FontFace, strokes: &mut Vec<Stroke<'static>>) -> DimensionLayout {
        let start = strokes.len();
        let layout = line.layout(self.style, self.dim_line.width_mm, &self.text_style, face, strokes);
        self.apply_dimension_layers(&mut strokes[start..]);
        layout
    }

    pub fn arc_targets(&self) -> impl Iterator<Item = (TopoId, Geometry)> + '_ {
        let arcs = self.data.arcs.iter().flat_map(|(&id, arc)| {
            let exact = arc.visible.is_empty().then(|| Geometry::Arc {
                center: self.transform.paper(arc.center.into()),
                radius_mm: arc.radius / self.transform.scale,
                start_rad: arc.start,
                sweep_rad: arc.sweep,
            });
            let visible = arc.visible.iter().map(|segment| {
                let [from, to] = segment.map(|point| self.transform.paper(point.into()));
                Geometry::Line { from, to }
            });
            exact.into_iter().chain(visible).map(move |geometry| (id, geometry))
        });
        let spheres = self.data.spheres.iter().filter_map(|&id| {
            let circle = self.data.projected_circles.get(&id)?;
            Some((
                id,
                Geometry::Arc {
                    center: self.transform.paper(circle.center.into()),
                    radius_mm: circle.radius / self.transform.scale,
                    start_rad: 0.0,
                    sweep_rad: std::f64::consts::TAU,
                },
            ))
        });
        arcs.chain(spheres)
    }

    pub(super) fn resolve_arc_length(&self, dimension: &ArcLengthDimension) -> Option<ArcLengthLine> {
        use std::f64::consts::TAU;
        let id = TopoId::parse(&dimension.arc)?;
        if let Some(circle) = self.data.projected_circles.get(&id)
            && !self.data.arcs.contains_key(&id)
        {
            let center = self.transform.paper(circle.center.into());
            let [dx, dy] = std::array::from_fn(|i| dimension.placement[i] - center[i]);
            let radius_mm = libm::hypot(dx, dy);
            let source_radius_mm = circle.radius / self.transform.scale;
            let nominal_mm = circle.radius * TAU;
            if radius_mm == 0.0 || radius_mm == source_radius_mm || !(radius_mm * TAU).is_finite() || nominal_mm <= 0.0 {
                return None;
            }
            let concentric = self.data.arcs.values().any(|other| other.center == circle.center && other.radius != circle.radius)
                || self.data.circles.iter().any(|&(c, r)| c == circle.center && r != circle.radius);
            return Some(ArcLengthLine { center, radius_mm, source_radius_mm, start_rad: 0.0, sweep_rad: TAU, nominal_mm, concentric });
        }
        let arc = self.data.arcs.get(&id)?;
        let center = self.transform.paper(arc.center.into());
        let [dx, dy] = std::array::from_fn(|i| dimension.placement[i] - center[i]);
        let radius_mm = libm::hypot(dx, dy);
        let source_radius_mm = arc.radius / self.transform.scale;
        let nominal_mm = arc.radius * arc.sweep;
        if radius_mm == 0.0 || radius_mm == source_radius_mm || !(radius_mm * arc.sweep).is_finite() || !nominal_mm.is_finite() || nominal_mm <= 0.0 {
            return None;
        }
        let concentric = self.data.arcs.values().any(|other| other.center == arc.center && other.radius != arc.radius)
            || self.data.circles.iter().any(|&(center, radius)| center == arc.center && radius != arc.radius);
        Some(ArcLengthLine { center, radius_mm, source_radius_mm, start_rad: arc.start, sweep_rad: arc.sweep, nominal_mm, concentric })
    }

    pub(super) fn layout_radius(&self, line: &RadiusLine, face: &FontFace, strokes: &mut Vec<Stroke<'static>>) -> DimensionLayout {
        let start = strokes.len();
        let layout = line.layout(self.style, self.dim_line.width_mm, &self.text_style, face, strokes);
        self.apply_dimension_layers(&mut strokes[start..]);
        layout
    }

    pub(super) fn layout_shared_radius(&self, line: &SharedRadiusLine, face: &FontFace, strokes: &mut Vec<Stroke<'static>>) -> DimensionLayout {
        let start = strokes.len();
        let layout = line.layout_with_leaders(self.style, self.leaders, self.dim_line.width_mm, &self.text_style, face, strokes);
        self.apply_dimension_layers(&mut strokes[start..]);
        layout
    }

    pub(super) fn layout_diameter(
        &self,
        line: &DiameterLine,
        sphere: SpherePrefix,
        holes: Option<u32>,
        face: &FontFace,
        strokes: &mut Vec<Stroke<'static>>,
    ) -> DimensionLayout {
        let start = strokes.len();
        let layout = if let Some(count) = holes {
            line.layout_holes_with_leaders(count, self.style, self.leaders, self.dim_line.width_mm, &self.text_style, face, strokes)
        } else {
            line.layout(sphere, self.style, self.dim_line.width_mm, &self.text_style, face, strokes)
        };
        self.apply_dimension_layers(&mut strokes[start..]);
        layout
    }

    pub(super) fn layout_slope(
        &self,
        line: &SlopeLine,
        format: SlopeFormat,
        face: &FontFace,
        strokes: &mut Vec<Stroke<'static>>,
    ) -> Option<DimensionLayout> {
        let start = strokes.len();
        let layout = line.layout(format, self.style, self.dim_line.width_mm, &self.text_style, face, strokes)?;
        self.apply_dimension_layers(&mut strokes[start..]);
        Some(layout)
    }

    pub(super) fn layout_chamfer(&self, line: &ChamferCallout, face: &FontFace, strokes: &mut Vec<Stroke<'static>>) -> DimensionLayout {
        let start = strokes.len();
        let layout = line.layout(self.style, self.dim_line.width_mm, &self.text_style, face, strokes);
        self.apply_dimension_layers(&mut strokes[start..]);
        layout
    }

    pub(super) fn layout_rect_section(&self, line: &RectSectionLine, face: &FontFace, strokes: &mut Vec<Stroke<'static>>) -> DimensionLayout {
        let start = strokes.len();
        let layout = line.layout(self.style, self.dim_line.width_mm, &self.text_style, face, strokes);
        self.apply_dimension_layers(&mut strokes[start..]);
        layout
    }

    /// Selects a ray through the visible portion nearest the pointer.
    pub fn radius_fraction(&self, id: TopoId, point: [f64; 2]) -> Option<f64> {
        let local = self.transform.local(point);
        if let Some(arc) = self.data.arcs.get(&id) {
            return arc_fraction(arc, local.into());
        }
        if let Some(circle) = self.data.projected_circles.get(&id) {
            let (dx, dy) = (local[0] - circle.center.x, local[1] - circle.center.y);
            if dx == 0.0 && dy == 0.0 {
                return Some(0.0);
            }
            return Some(libm::atan2(dy, dx).rem_euclid(std::f64::consts::TAU) / std::f64::consts::TAU);
        }
        None
    }

    pub fn arc_radius(&self, id: TopoId) -> Option<f64> {
        self.data.arcs.get(&id).map(|arc| arc.radius).or_else(|| self.data.projected_circles.get(&id).map(|circle| circle.radius))
    }

    pub fn small_fillet_corner(&self, id: TopoId) -> Option<Vec2> {
        self.data.small_fillet_corners.get(&id).copied()
    }

    pub fn resolve_shared_radius(&self, dimension: &RadiusDimension) -> Option<SharedRadiusLine> {
        if dimension.shared_arcs.is_empty() || !dimension.placement.iter().all(|x| x.is_finite()) {
            return None;
        }
        let primary = RadiusAnchor { arc: dimension.arc.clone(), fraction: dimension.fraction };
        let mut tips = Vec::with_capacity(1 + dimension.shared_arcs.len());
        let mut expected_radius = None;
        for anchor in std::iter::once(&primary).chain(&dimension.shared_arcs) {
            let id = TopoId::parse(&anchor.arc)?;
            if !(0.0..=1.0).contains(&anchor.fraction) {
                return None;
            }
            let tip = if let Some(arc) = self.data.arcs.get(&id) {
                let radius_mm = arc.radius / self.transform.scale;
                if !(radius_mm.is_finite() && radius_mm > 0.0) {
                    return None;
                }
                match expected_radius {
                    None => expected_radius = Some(arc.radius),
                    Some(r0) if (arc.radius - r0).abs() > 1e-6 * r0.max(1.0) => return None,
                    Some(_) => {}
                }
                if let Some(&corner) = self.data.small_fillet_corners.get(&id) {
                    self.transform.paper(corner.into())
                } else {
                    let angle = arc.start + anchor.fraction * arc.sweep;
                    let (sin, cos) = libm::sincos(angle);
                    let fraction = if arc.visible.is_empty() {
                        anchor.fraction
                    } else {
                        let source = Vec2::new(arc.center.x + arc.radius * cos, arc.center.y + arc.radius * sin);
                        arc_fraction(arc, source)?
                    };
                    let (sin, cos) = libm::sincos(arc.start + fraction * arc.sweep);
                    let center = self.transform.paper(arc.center.into());
                    [center[0] + cos * radius_mm, center[1] + sin * radius_mm]
                }
            } else {
                let circle = self.data.projected_circles.get(&id)?;
                let radius_mm = circle.radius / self.transform.scale;
                if !(radius_mm.is_finite() && radius_mm > 0.0) {
                    return None;
                }
                match expected_radius {
                    None => expected_radius = Some(circle.radius),
                    Some(r0) if (circle.radius - r0).abs() > 1e-6 * r0.max(1.0) => return None,
                    Some(_) => {}
                }
                let (sin, cos) = libm::sincos(anchor.fraction * std::f64::consts::TAU);
                let center = self.transform.paper(circle.center.into());
                [center[0] + cos * radius_mm, center[1] + sin * radius_mm]
            };
            tips.push(tip);
        }
        Some(SharedRadiusLine { tips, placement: dimension.placement, nominal_mm: expected_radius? })
    }

    pub(super) fn resolve_radius(&self, dimension: &RadiusDimension) -> Option<RadiusLine> {
        if !dimension.shared_arcs.is_empty() {
            return None;
        }
        if !(0.0..=1.0).contains(&dimension.fraction) || !dimension.placement.iter().all(|x| x.is_finite()) {
            return None;
        }
        let id = TopoId::parse(&dimension.arc)?;
        if let Some(circle) = self.data.projected_circles.get(&id)
            && !self.data.arcs.contains_key(&id)
        {
            let radius_mm = circle.radius / self.transform.scale;
            if !(radius_mm.is_finite() && radius_mm > 0.0)
                || (dimension.line_style == RadiusStyle::Jogged && radius_mm <= self.style.arrow_length_mm + self.text_style.height_mm)
            {
                return None;
            }
            let (sin, cos) = libm::sincos(dimension.fraction * std::f64::consts::TAU);
            return Some(RadiusLine {
                center: self.transform.paper(circle.center.into()),
                radius_mm,
                direction: [cos, sin],
                placement: dimension.placement,
                nominal_mm: circle.radius,
                line_style: dimension.line_style,
                corner: None,
                sphere: dimension.sphere,
            });
        }
        let arc = self.data.arcs.get(&id)?;
        let radius_mm = arc.radius / self.transform.scale;
        if !(radius_mm.is_finite() && radius_mm > 0.0)
            || (dimension.line_style == RadiusStyle::Jogged && radius_mm <= self.style.arrow_length_mm + self.text_style.height_mm)
        {
            return None;
        }
        let angle = arc.start + dimension.fraction * arc.sweep;
        let (sin, cos) = libm::sincos(angle);
        let fraction = if arc.visible.is_empty() {
            dimension.fraction
        } else {
            let source = Vec2::new(arc.center.x + arc.radius * cos, arc.center.y + arc.radius * sin);
            arc_fraction(arc, source)?
        };
        let (sin, cos) = libm::sincos(arc.start + fraction * arc.sweep);
        Some(RadiusLine {
            center: self.transform.paper(arc.center.into()),
            radius_mm,
            direction: [cos, sin],
            placement: dimension.placement,
            nominal_mm: arc.radius,
            line_style: dimension.line_style,
            corner: self.data.small_fillet_corners.get(&id).map(|&p| self.transform.paper(p.into())),
            sphere: dimension.sphere,
        })
    }

    fn diameter_circle(&self, id: TopoId, style: DiameterStyle) -> Option<&ProjectedCircle> {
        self.data.projected_circles.get(&id).or_else(|| {
            if style != DiameterStyle::Inside {
                return None;
            }
            Some(&self.data.hole_patterns.rings.get(&id)?.circle)
        })
    }

    pub fn diameter_targets(&self, style: DiameterStyle) -> Vec<(TopoId, Geometry)> {
        let mut out = Vec::new();
        if matches!(style, DiameterStyle::Inside | DiameterStyle::Outside | DiameterStyle::Broken | DiameterStyle::Holes) {
            let rings = self.data.hole_patterns.rings.iter().filter(|_| style == DiameterStyle::Inside).map(|(id, r)| (id, &r.circle));
            for (&id, circle) in self.data.projected_circles.iter().chain(rings) {
                if style == DiameterStyle::Holes && !self.data.hole_patterns.counts.contains_key(&id) {
                    continue;
                }
                out.push((
                    id,
                    Geometry::Arc {
                        center: self.transform.paper(circle.center.into()),
                        radius_mm: circle.radius / self.transform.scale,
                        start_rad: 0.0,
                        sweep_rad: std::f64::consts::TAU,
                    },
                ));
            }
        }
        if matches!(style, DiameterStyle::Outside | DiameterStyle::Stepped | DiameterStyle::Broken) {
            for (&id, cyl) in &self.data.cylinders {
                for segment in cyl.visible_sides.iter().flatten() {
                    let [from, to] = segment.map(|point| self.transform.paper(point.into()));
                    out.push((id, Geometry::Line { from, to }));
                }
            }
        }
        if style == DiameterStyle::Holes {
            for (&id, link) in &self.data.section_hole_links {
                if link.candidates.is_empty() {
                    continue;
                }
                if let Some(cyl) = self.data.cylinders.get(&id) {
                    for segment in cyl.visible_sides.iter().flatten() {
                        let [from, to] = segment.map(|point| self.transform.paper(point.into()));
                        out.push((id, Geometry::Line { from, to }));
                    }
                }
            }
        }
        if style == DiameterStyle::Broken {
            out.extend(self.arc_targets());
        }
        out
    }

    pub fn diameter_fraction(&self, id: TopoId, style: DiameterStyle, point: [f64; 2]) -> Option<f64> {
        use std::f64::consts::TAU;

        let local = Vec2::from(self.transform.local(point));
        if let Some(circle) = self.diameter_circle(id, style)
            && matches!(style, DiameterStyle::Inside | DiameterStyle::Outside | DiameterStyle::Broken | DiameterStyle::Holes)
        {
            let (dx, dy) = (local.x - circle.center.x, local.y - circle.center.y);
            if dx == 0.0 && dy == 0.0 {
                return Some(0.0);
            }
            return Some(libm::atan2(dy, dx).rem_euclid(TAU) / TAU);
        }
        if style == DiameterStyle::Broken
            && let Some(arc) = self.data.arcs.get(&id)
        {
            return arc_fraction(arc, local);
        }
        if matches!(style, DiameterStyle::Outside | DiameterStyle::Stepped | DiameterStyle::Holes | DiameterStyle::Broken)
            && let Some(cyl) = self.data.cylinders.get(&id)
        {
            let (min_t, max_t) = cylinder_axial_bounds(cyl)?;
            if max_t <= min_t {
                return Some(0.5);
            }
            let t = (local.x - cyl.axis_origin.x) * cyl.axis_dir.x + (local.y - cyl.axis_origin.y) * cyl.axis_dir.y;
            return Some(((t - min_t) / (max_t - min_t)).clamp(0.0, 1.0));
        }
        None
    }

    pub(super) fn hole_count(&self, d: &DiameterDimension) -> Option<u32> {
        let id = TopoId::parse(&d.diameter_target)?;
        if let Some(count) = self.data.hole_patterns.counts.get(&id).copied() {
            return Some(count);
        }
        let link = self.data.section_hole_links.get(&id)?;
        if let Some(group_str) = d.hole_group.as_deref() {
            let group_id = TopoId::parse(group_str)?;
            return link.candidates.iter().find(|c| c.group_id == group_id).map(|c| c.count);
        }
        (link.candidates.len() == 1).then(|| link.candidates[0].count)
    }

    pub(super) fn resolve_diameter(&self, dimension: &DiameterDimension) -> Option<DiameterLine> {
        use std::f64::consts::TAU;

        if !(0.0..=1.0).contains(&dimension.fraction) || !dimension.placement.iter().all(|x| x.is_finite()) {
            return None;
        }
        let id = TopoId::parse(&dimension.diameter_target)?;
        match dimension.diameter_style {
            DiameterStyle::Inside | DiameterStyle::Holes => {
                if let Some(circle) = self.diameter_circle(id, dimension.diameter_style) {
                    let radius_mm = circle.radius / self.transform.scale;
                    if !(radius_mm.is_finite() && radius_mm > 0.0) {
                        return None;
                    }
                    let (sin, cos) = libm::sincos(dimension.fraction * TAU);
                    return Some(DiameterLine::Inside {
                        center: self.transform.paper(circle.center.into()),
                        radius_mm,
                        direction: [cos, sin],
                        placement: dimension.placement,
                        nominal_mm: circle.radius * 2.0,
                    });
                }
                if dimension.diameter_style == DiameterStyle::Holes
                    && let Some(cyl) = self.data.cylinders.get(&id)
                {
                    let (min_t, max_t) = cylinder_axial_bounds(cyl)?;
                    let t = min_t + dimension.fraction * (max_t - min_t);
                    let normal = Vec2::new(-cyl.axis_dir.y, cyl.axis_dir.x);
                    let mid = Vec2::new(cyl.axis_origin.x + cyl.axis_dir.x * t, cyl.axis_origin.y + cyl.axis_dir.y * t);
                    let anchors =
                        [-1.0, 1.0].map(|sign| self.transform.paper([mid.x + normal.x * sign * cyl.radius, mid.y + normal.y * sign * cyl.radius]));
                    let direction = if normal.x.abs() > 1.0 - 1e-6 {
                        LinearDirection::Horizontal
                    } else if normal.y.abs() > 1.0 - 1e-6 {
                        LinearDirection::Vertical
                    } else {
                        LinearDirection::Aligned
                    };
                    return Some(DiameterLine::Outside(LinearDimension {
                        anchors,
                        direction,
                        placement: dimension.placement,
                        nominal_mm: cyl.radius * 2.0,
                        mark: LinearMark::Plain,
                        reference: false,
                    }));
                }
                None
            }
            DiameterStyle::Outside => {
                if let Some(circle) = self.data.projected_circles.get(&id) {
                    let center = self.transform.paper(circle.center.into());
                    let r = circle.radius;
                    let dx = (dimension.placement[0] - center[0]).abs();
                    let dy = (dimension.placement[1] - center[1]).abs();
                    let (anchors, direction) = if dx >= dy {
                        (
                            [
                                self.transform.paper([circle.center.x, circle.center.y - r]),
                                self.transform.paper([circle.center.x, circle.center.y + r]),
                            ],
                            LinearDirection::Vertical,
                        )
                    } else {
                        (
                            [
                                self.transform.paper([circle.center.x - r, circle.center.y]),
                                self.transform.paper([circle.center.x + r, circle.center.y]),
                            ],
                            LinearDirection::Horizontal,
                        )
                    };
                    return Some(DiameterLine::Outside(LinearDimension {
                        anchors,
                        direction,
                        placement: dimension.placement,
                        nominal_mm: r * 2.0,
                        mark: LinearMark::Plain,
                        reference: false,
                    }));
                }
                let cyl = self.data.cylinders.get(&id)?;
                let (min_t, max_t) = cylinder_axial_bounds(cyl)?;
                let t = min_t + dimension.fraction * (max_t - min_t);
                let normal = Vec2::new(-cyl.axis_dir.y, cyl.axis_dir.x);
                let mid = Vec2::new(cyl.axis_origin.x + cyl.axis_dir.x * t, cyl.axis_origin.y + cyl.axis_dir.y * t);
                let anchors =
                    [-1.0, 1.0].map(|sign| self.transform.paper([mid.x + normal.x * sign * cyl.radius, mid.y + normal.y * sign * cyl.radius]));
                let direction = if normal.x.abs() > 1.0 - 1e-6 {
                    LinearDirection::Horizontal
                } else if normal.y.abs() > 1.0 - 1e-6 {
                    LinearDirection::Vertical
                } else {
                    LinearDirection::Aligned
                };
                Some(DiameterLine::Outside(LinearDimension {
                    anchors,
                    direction,
                    placement: dimension.placement,
                    nominal_mm: cyl.radius * 2.0,
                    mark: LinearMark::Plain,
                    reference: false,
                }))
            }
            DiameterStyle::Broken => {
                if let Some(circle) = self.data.projected_circles.get(&id) {
                    let radius_mm = circle.radius / self.transform.scale;
                    if !(radius_mm.is_finite() && radius_mm > 0.0) {
                        return None;
                    }
                    let (sin, cos) = libm::sincos(dimension.fraction * TAU);
                    return Some(DiameterLine::Broken {
                        center: self.transform.paper(circle.center.into()),
                        radius_mm,
                        direction: [cos, sin],
                        placement: dimension.placement,
                        nominal_mm: circle.radius * 2.0,
                    });
                }
                if let Some(arc) = self.data.arcs.get(&id) {
                    let radius_mm = arc.radius / self.transform.scale;
                    if !(radius_mm.is_finite() && radius_mm > 0.0) {
                        return None;
                    }
                    let angle = arc.start + dimension.fraction * arc.sweep;
                    let (sin, cos) = libm::sincos(angle);
                    let fraction = if arc.visible.is_empty() {
                        dimension.fraction
                    } else {
                        let source = Vec2::new(arc.center.x + arc.radius * cos, arc.center.y + arc.radius * sin);
                        arc_fraction(arc, source)?
                    };
                    let (sin, cos) = libm::sincos(arc.start + fraction * arc.sweep);
                    return Some(DiameterLine::Broken {
                        center: self.transform.paper(arc.center.into()),
                        radius_mm,
                        direction: [cos, sin],
                        placement: dimension.placement,
                        nominal_mm: arc.radius * 2.0,
                    });
                }
                let cyl = self.data.cylinders.get(&id)?;
                let (min_t, max_t) = cylinder_axial_bounds(cyl)?;
                let t = min_t + dimension.fraction * (max_t - min_t);
                let normal = Vec2::new(-cyl.axis_dir.y, cyl.axis_dir.x);
                let local_place = Vec2::from(self.transform.local(dimension.placement));
                let signed = (local_place.x - cyl.axis_origin.x) * normal.x + (local_place.y - cyl.axis_origin.y) * normal.y;
                let sign = if signed >= 0.0 { 1.0 } else { -1.0 };
                let center_model = [cyl.axis_origin.x + cyl.axis_dir.x * t, cyl.axis_origin.y + cyl.axis_dir.y * t];
                let radius_mm = cyl.radius / self.transform.scale;
                if !(radius_mm.is_finite() && radius_mm > 0.0) {
                    return None;
                }
                Some(DiameterLine::Broken {
                    center: self.transform.paper(center_model),
                    radius_mm,
                    direction: [normal.x * sign, normal.y * sign],
                    placement: dimension.placement,
                    nominal_mm: cyl.radius * 2.0,
                })
            }
            DiameterStyle::Stepped => {
                let cyl = self.data.cylinders.get(&id)?;
                let normal = Vec2::new(-cyl.axis_dir.y, cyl.axis_dir.x);
                let local_place = Vec2::from(self.transform.local(dimension.placement));
                let signed = (local_place.x - cyl.axis_origin.x) * normal.x + (local_place.y - cyl.axis_origin.y) * normal.y;
                let mut side_idx = usize::from(signed < 0.0);
                if cyl.visible_sides[side_idx].is_empty() {
                    side_idx = 1 - side_idx;
                }
                let segments = &cyl.visible_sides[side_idx];
                if segments.is_empty() {
                    return None;
                }
                let (min_t, max_t) = segments_axial_bounds(segments, cyl.axis_origin, cyl.axis_dir)?;
                let t = min_t + dimension.fraction * (max_t - min_t);
                let sign = if side_idx == 0 { 1.0 } else { -1.0 };
                let tip_model = [
                    cyl.axis_origin.x + cyl.axis_dir.x * t + normal.x * sign * cyl.radius,
                    cyl.axis_origin.y + cyl.axis_dir.y * t + normal.y * sign * cyl.radius,
                ];
                Some(DiameterLine::Stepped {
                    tip: self.transform.paper(tip_model),
                    normal: [normal.x * sign, normal.y * sign],
                    placement: dimension.placement,
                    nominal_mm: cyl.radius * 2.0,
                })
            }
        }
    }

    pub fn predominant_radius(&self, dimensioned_arcs: &BTreeSet<TopoId>) -> Option<(f64, usize)> {
        let mut counts: BTreeMap<u64, (f64, usize)> = BTreeMap::new();
        for (&id, arc) in &self.data.arcs {
            if dimensioned_arcs.contains(&id) || !arc.radius.is_finite() || arc.radius <= 0.0 {
                continue;
            }
            let key = (arc.radius * 1e6).round() as u64;
            counts.entry(key).and_modify(|(_, count)| *count += 1).or_insert((arc.radius, 1));
        }
        counts.into_values().max_by(|(r_a, c_a), (r_b, c_b)| c_a.cmp(c_b).then_with(|| r_b.total_cmp(r_a)))
    }

    /// Model-space point of a linear anchor, for closed-chain detection.
    pub(super) fn anchor_point(&self, anchor: &Anchor) -> Option<[f64; 2]> {
        let points = self.data.targets.get(&(TopoId::parse(&anchor.id)?, anchor.kind))?;
        Some(points[0])
    }

    pub fn targets(&self, direction: LinearDirection) -> impl Iterator<Item = (TopoId, AnchorKind, [[f64; 2]; 2])> + '_ {
        self.data
            .targets
            .iter()
            .filter(move |&(&(_, kind), &points)| kind != AnchorKind::Edge && supports(kind, points, direction))
            .map(|(&(id, kind), &points)| (id, kind, points.map(|p| self.transform.paper(p))))
    }

    fn edge_segments<'a>(&'a self, edges: &'a BTreeMap<TopoId, ProjectedStraightEdge>) -> impl Iterator<Item = (TopoId, [[f64; 2]; 2])> + 'a {
        edges.iter().flat_map(move |(&id, edge)| edge.visible.iter().map(move |segment| (id, segment.map(|p| self.transform.paper(p.into())))))
    }

    pub fn straight_targets(&self) -> impl Iterator<Item = (TopoId, [[f64; 2]; 2])> + '_ {
        self.edge_segments(&self.data.straight_edges)
    }

    pub fn edge_targets(&self) -> impl Iterator<Item = (TopoId, [[f64; 2]; 2])> + '_ {
        self.straight_targets().chain(self.edge_segments(&self.data.hole_patterns.axes))
    }

    pub fn angular_targets(&self) -> impl Iterator<Item = (TopoId, [[f64; 2]; 2])> + '_ {
        self.edge_targets()
    }

    /// Curves selectable by a radius or arc-length tool: visible arcs and full circles.
    pub fn curve_targets(&self) -> impl Iterator<Item = (TopoId, Geometry)> + '_ {
        use std::f64::consts::TAU;
        let centers = self.data.projected_circles.iter().filter(|(id, _)| !self.data.spheres.contains(id) && !self.data.arcs.contains_key(id)).map(
            |(&id, circle)| {
                (
                    id,
                    Geometry::Arc {
                        center: self.transform.paper(circle.center.into()),
                        radius_mm: circle.radius / self.transform.scale,
                        start_rad: 0.0,
                        sweep_rad: TAU,
                    },
                )
            },
        );
        self.arc_targets().chain(centers)
    }

    fn angular_lines(&self, edges: &[String; 2]) -> Option<[&ProjectedStraightEdge; 2]> {
        let [a, b] = edges.each_ref().map(|id| {
            let key = TopoId::parse(id)?;
            self.data.straight_edges.get(&key).or_else(|| self.data.hole_patterns.axes.get(&key))
        });
        let (a, b) = (a?, b?);
        let [p, q] = a.endpoints;
        let [r, s] = b.endpoints;
        (!parallel2d(p, q, r, s)).then_some([a, b])
    }

    pub fn angular_pair(&self, edges: &[String; 2]) -> bool {
        self.angular_lines(edges).is_some()
    }

    pub(super) fn resolve_angle(&self, dimension: &AngularDimension) -> Option<AngularLine> {
        use std::f64::consts::{PI, TAU};

        let edges = self.angular_lines(&dimension.edges)?;
        let [[a, b], [c, d]] = edges.map(|edge| edge.endpoints);
        let side_a = orient2d_det(c, d, a);
        let side_b = orient2d_det(c, d, b);
        let at = side_a / (side_a - side_b);
        let center = Vec2::new(a.x + at * (b.x - a.x), a.y + at * (b.y - a.y));
        let origin = self.transform.paper(center.into());
        let [dx, dy] = std::array::from_fn(|i| dimension.placement[i] - origin[i]);
        let radius_mm = libm::hypot(dx, dy);
        if radius_mm == 0.0 || !(radius_mm * PI).is_finite() {
            return None;
        }
        if dimension.from_zero {
            // The first edge is the zero ray; the second is this member's ray. The value
            // is the angle between them, positive in the series' direction (figure 68).
            let zero = outward_ray(edges[0], center)?;
            let measured = outward_ray(edges[1], center)?;
            let mut sweep_rad = (measured - zero).rem_euclid(TAU);
            if sweep_rad > PI {
                sweep_rad -= TAU;
            }
            if sweep_rad == 0.0 || sweep_rad.abs() >= PI {
                return None;
            }
            // Radial extension lines start at the centre so they pass through the holes
            // on the rays, as the centre lines of figure 68 do.
            return Some(AngularLine {
                center: origin,
                radius_mm,
                start_rad: zero,
                sweep_rad,
                extensions_from: [0.0; 2],
                from_zero: true,
                reference: dimension.reference,
            });
        }
        let mut rays: [(f64, usize); 4] = std::array::from_fn(|index| {
            let edge = index / 2;
            // Compute both directions directly. Adding PI to a rounded angle can
            // move the bisector of a symmetric pair by one representable value.
            let [a, b] = edges[edge].endpoints;
            let (from, to) = if index % 2 == 0 { (a, b) } else { (b, a) };
            let angle = libm::atan2(to.y - from.y, to.x - from.x);
            (angle.rem_euclid(TAU), edge)
        });
        rays.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
        let cursor = libm::atan2(dy, dx).rem_euclid(TAU);
        let end = rays.partition_point(|&(angle, _)| angle <= cursor) % 4;
        let start = (end + 3) % 4;
        let (start_rad, sweep_rad) = (rays[start].0, (rays[end].0 - rays[start].0).rem_euclid(TAU));
        if !(0.0..PI).contains(&sweep_rad) || sweep_rad == 0.0 {
            return None;
        }
        let extensions_from = [start, end].map(|ray| self.extension_source(edges[rays[ray].1], rays[ray].0, center, radius_mm));
        Some(AngularLine { center: origin, radius_mm, start_rad, sweep_rad, extensions_from, from_zero: false, reference: dimension.reference })
    }

    /// Radial distance on paper at which an edge starts along its ray from the vertex.
    fn extension_source(&self, edge: &ProjectedStraightEdge, angle: f64, center: Vec2, radius_mm: f64) -> f64 {
        let (sin, cos) = libm::sincos(angle);
        edge.visible
            .iter()
            .map(|segment| {
                let [a, b] = segment.map(|p| ((p.x - center.x) * cos + (p.y - center.y) * sin) / self.transform.scale);
                radius_mm.clamp(a.min(b), a.max(b)).max(0.0)
            })
            .min_by(|a, b| (a - radius_mm).abs().total_cmp(&(b - radius_mm).abs()))
            .unwrap_or_default()
    }

    pub fn resolve(&self, dimension: &DrawingDimension) -> Option<LinearDimension> {
        if !dimension.placement.iter().all(|value| value.is_finite()) {
            return None;
        }
        let [a, b] = dimension.anchors.each_ref().map(|anchor| {
            let &points = self.data.targets.get(&(TopoId::parse(&anchor.id)?, anchor.kind))?;
            supports(anchor.kind, points, dimension.direction).then_some(points)
        });
        let [a, b] = [a?, b?];
        let edge_supports = dimension.anchors.iter().all(|anchor| anchor.kind == AnchorKind::Edge);
        if edge_supports {
            let (a0, a1) = (Vec2::from(a[0]), Vec2::from(a[1]));
            let (b0, b1) = (Vec2::from(b[0]), Vec2::from(b[1]));
            if a0 == a1 || b0 == b1 || !parallel2d(a0, a1, b0, b1) {
                return None;
            }
        }
        let (anchors, nominal_mm) = if edge_supports && dimension.direction == LinearDirection::Aligned {
            let [a0x, a0y] = a[0];
            let [b0x, b0y] = b[0];
            let dx = a[1][0] - a0x;
            let dy = a[1][1] - a0y;
            let length = libm::hypot(dx, dy);
            if length == 0.0 || !length.is_finite() {
                return None;
            }
            let (ux, uy) = (dx / length, dy / length);
            let nominal_mm = (ux * (b0y - a0y) - uy * (b0x - a0x)).abs();
            if nominal_mm == 0.0 || !nominal_mm.is_finite() {
                return None;
            }
            let a_span: (f64, f64) = (0.0, dx * ux + dy * uy);
            let b_span = ((b[0][0] - a0x) * ux + (b[0][1] - a0y) * uy, (b[1][0] - a0x) * ux + (b[1][1] - a0y) * uy);
            let (a_lo, a_hi) = (a_span.0.min(a_span.1), a_span.0.max(a_span.1));
            let (b_lo, b_hi) = (b_span.0.min(b_span.1), b_span.0.max(b_span.1));
            let local = self.transform.local(dimension.placement);
            let desired = (local[0] - a0x) * ux + (local[1] - a0y) * uy;
            let s = if b_lo <= a_hi && a_lo <= b_hi { desired.clamp(a_lo.max(b_lo), a_hi.min(b_hi)) } else { desired.clamp(a_lo, a_hi) };
            let from = [a0x + ux * s, a0y + uy * s];
            let foot = (from[0] - b0x) * ux + (from[1] - b0y) * uy;
            let to = [b0x + ux * foot, b0y + uy * foot];
            ([from, to], nominal_mm)
        } else {
            let anchors = match dimension.direction {
                LinearDirection::Aligned => [a[0], b[0]],
                direction => {
                    let across = usize::from(direction == LinearDirection::Horizontal);
                    let offset = self.transform.local(dimension.placement)[across];
                    let pick = |[start, end]: [[f64; 2]; 2]| {
                        let delta = end[across] - start[across];
                        let t = if delta != 0.0 { ((offset - start[across]) / delta).clamp(0.0, 1.0) } else { 0.0 };
                        std::array::from_fn(|axis| start[axis] + t * (end[axis] - start[axis]))
                    };
                    [pick(a), pick(b)]
                }
            };
            let [from, to] = anchors;
            let nominal_mm = match dimension.direction {
                LinearDirection::Horizontal => (to[0] - from[0]).abs(),
                LinearDirection::Vertical => (to[1] - from[1]).abs(),
                LinearDirection::Aligned => libm::hypot(to[0] - from[0], to[1] - from[1]),
            };
            (anchors, nominal_mm)
        };
        if nominal_mm == 0.0 || !nominal_mm.is_finite() {
            return None;
        }
        Some(LinearDimension {
            anchors: anchors.map(|p| self.transform.paper(p)),
            direction: dimension.direction,
            placement: dimension.placement,
            nominal_mm,
            mark: if dimension.from_zero {
                if dimension.square || dimension.direction == LinearDirection::Aligned {
                    return None;
                }
                LinearMark::Ordinate
            } else if dimension.square {
                LinearMark::Square
            } else {
                LinearMark::Plain
            },
            reference: dimension.reference,
        })
    }

    pub(super) fn record_chamfer(&mut self, id: TopoId, leg: Option<f64>) {
        let Some(edge) = self.data.straight_edges.get(&id) else { return };
        let Some(leg) = leg else {
            self.chamfer_legs.insert(id, None);
            return;
        };
        // Replay the offsets from either possible corner. Subtracting rounded world
        // coordinates can lose the exact equality of two identical model offsets.
        let matches = |p: f64, q: f64| p != q && (p + leg == q || p - leg == q);
        let [a, b] = edge.endpoints;
        if (matches(a.x, b.x) && matches(b.y, a.y)) || (matches(b.x, a.x) && matches(a.y, b.y)) {
            self.chamfer_legs.insert(id, Some(leg));
        }
    }

    fn chamfer_edge(&self, id: TopoId, omitted: bool) -> Option<([Vec2; 2], f64)> {
        let edge = self.data.straight_edges.get(&id)?;
        let [a, b] = edge.endpoints;
        if edge.visible.is_empty() || a.x == b.x {
            return None;
        }
        let leg = match self.chamfer_legs.get(&id) {
            Some(&leg) => leg?,
            None if [1., -1.].into_iter().any(|dy| parallel2d(a, b, Vec2::new(0., 0.), Vec2::new(1., dy))) => (a.x - b.x).abs(),
            None => return None,
        };
        // GOST 2.307-2011 §5.44 limits the leg on paper.
        (!omitted || leg / self.transform.scale <= 1.0).then_some(([a, b], leg))
    }

    pub fn chamfer_targets(&self, omitted: bool) -> impl Iterator<Item = (TopoId, [[f64; 2]; 2])> + '_ {
        self.straight_targets().filter(move |(id, _)| self.chamfer_edge(*id, omitted).is_some())
    }

    pub(super) fn resolve_chamfer(&self, dimension: &ChamferDimension) -> Option<LinearDimension> {
        let ([a, b], nominal_mm) = self.chamfer_edge(TopoId::parse(&dimension.chamfer_edge)?, dimension.omitted)?;
        let anchors = [a, b].map(|p| self.transform.paper(p.into()));
        let placement = dimension.placement;
        if !placement.iter().all(|v| v.is_finite()) {
            return None;
        }
        let distance = |i: usize| (placement[i] - (anchors[0][i] + anchors[1][i]) * 0.5).abs();
        let direction = if distance(1) >= distance(0) { LinearDirection::Horizontal } else { LinearDirection::Vertical };
        Some(LinearDimension { anchors, placement, direction, nominal_mm, mark: LinearMark::Chamfer45, reference: false })
    }

    fn incline(&self, id: TopoId) -> Option<([Vec2; 2], f64)> {
        let edge = self.data.straight_edges.get(&id)?;
        let [a, b] = edge.endpoints;
        let slope = (b.y - a.y) / (b.x - a.x);
        (slope.is_finite() && slope != 0.0 && !edge.visible.is_empty()).then_some((edge.endpoints, slope))
    }

    pub fn slope_targets(&self) -> impl Iterator<Item = (TopoId, [[f64; 2]; 2])> + '_ {
        self.straight_targets().filter(|(id, _)| self.incline(*id).is_some())
    }

    // Opposite generators of a horizontal cone must span a common axial interval.
    pub fn taper_gradient(&self, first: TopoId, second: TopoId) -> Option<f64> {
        Some(self.taper_geometry(first, second)?.0)
    }

    fn taper_geometry(&self, first: TopoId, second: TopoId) -> Option<(f64, [Vec2; 2])> {
        let ordered = |[a, b]: [Vec2; 2]| if a.x < b.x { [a, b] } else { [b, a] };
        let (first_edge, m) = self.incline(first)?;
        let [a, b] = ordered(first_edge);
        let [c, d] = ordered(self.incline(second)?.0);
        let mirror = |p: Vec2| Vec2::new(p.x, -p.y);
        if a.x.max(c.x) >= b.x.min(d.x) || !parallel2d(a, b, mirror(c), mirror(d)) {
            return None;
        }
        // At each end of the overlap one generator has an exact endpoint.
        let left = if a.x >= c.x { orient2d_det(c, d, a) } else { -orient2d_det(a, b, c) };
        let right = if b.x <= d.x { orient2d_det(c, d, b) } else { -orient2d_det(a, b, d) };
        if left != 0.0 && right != 0.0 && left.signum() != right.signum() {
            return None;
        }
        let side = if left != 0.0 { left } else { right };
        let start = a.x.max(c.x);
        let end = b.x.min(d.x);
        let y = (a.y + m * (start - a.x) + c.y - m * (start - c.x)) / 2.0;
        (side != 0.0 && y.is_finite()).then_some((2.0 * m * side.signum(), [Vec2::new(start, y), Vec2::new(end, y)]))
    }

    pub(super) fn resolve_slope(&self, d: &SlopeDimension) -> Option<SlopeLine> {
        let id = TopoId::parse(&d.slope_edge)?;
        let edge = self.data.straight_edges.get(&id)?;
        let [a, b] = edge.endpoints;
        let tip = Vec2::new(a.x + (b.x - a.x) * d.fraction, a.y + (b.y - a.y) * d.fraction);
        let (gradient, segment) = match (&d.opposite, d.format) {
            (Some(other), SlopeFormat::Taper) => self.taper_geometry(id, TopoId::parse(other)?)?,
            (_, SlopeFormat::Taper) | (Some(_), _) => return None,
            _ => {
                let segment =
                    if d.direct { *edge.visible.iter().find(|[p, q]| (p.x.min(q.x)..=p.x.max(q.x)).contains(&tip.x))? } else { edge.endpoints };
                (self.incline(id)?.1, segment)
            }
        };
        if !gradient.is_finite()
            || !(1.0 / gradient).is_finite()
            || !(gradient * 1000.0).is_finite()
            || !(0.0..=1.0).contains(&d.fraction)
            || !d.placement.iter().all(|x| x.is_finite())
        {
            return None;
        }
        let baseline = d.direct.then(|| {
            let [p, q] = segment;
            let ordered = if p.x < q.x { [p, q] } else { [q, p] };
            ordered.map(|v| self.transform.paper(v.into()))
        });
        Some(SlopeLine {
            tip: self.transform.paper(tip.into()),
            placement: d.placement,
            gradient: gradient.abs(),
            rises_right: gradient > 0.0,
            baseline,
        })
    }

    pub fn slope_fraction(&self, id: TopoId, point: [f64; 2]) -> Option<f64> {
        Some(self.segment_fraction(self.incline(id)?.0, point))
    }

    pub fn edge_fraction(&self, id: TopoId, point: [f64; 2]) -> Option<f64> {
        let edge = self.data.straight_edges.get(&id)?;
        let [a, b] = edge.visible.first().copied().unwrap_or(edge.endpoints);
        Some(self.segment_fraction([a, b], point))
    }

    fn segment_fraction(&self, [a, b]: [Vec2; 2], point: [f64; 2]) -> f64 {
        let [ax, ay] = self.transform.paper(a.into());
        let [bx, by] = self.transform.paper(b.into());
        let (dx, dy) = (bx - ax, by - ay);
        let len_sq = dx * dx + dy * dy;
        if len_sq == 0.0 {
            return 0.5;
        }
        (((point[0] - ax) * dx + (point[1] - ay) * dy) / len_sq).clamp(0.0, 1.0)
    }

    fn rect_edges_resolved(&self, edges: &[String; 2]) -> Option<[(&ProjectedStraightEdge, f64); 2]> {
        let [a, b] = edges.each_ref().map(|id| {
            let key = TopoId::parse(id)?;
            self.data.straight_edges.get(&key).or_else(|| self.data.hole_patterns.axes.get(&key))
        });
        let (a, b) = (a?, b?);
        let [p0, p1] = a.endpoints;
        let [q0, q1] = b.endpoints;
        let (da, db) = (Vec2::new(p1.x - p0.x, p1.y - p0.y), Vec2::new(q1.x - q0.x, q1.y - q0.y));
        let (la, lb) = (libm::hypot(da.x, da.y), libm::hypot(db.x, db.y));
        if la == 0.0 || lb == 0.0 {
            return None;
        }
        let cos = (da.x * db.x + da.y * db.y).abs() / (la * lb);
        (cos <= 1e-6).then_some([(a, la), (b, lb)])
    }

    pub fn rect_section_pair(&self, edges: &[String; 2]) -> bool {
        self.rect_edges_resolved(edges).is_some()
    }

    pub(super) fn resolve_rect_section(&self, dimension: &RectSectionDimension) -> Option<RectSectionLine> {
        if !(0.0..=1.0).contains(&dimension.fraction) || !dimension.placement.iter().all(|x| x.is_finite()) {
            return None;
        }
        let [(first, first_side_mm), (_, second_side_mm)] = self.rect_edges_resolved(&dimension.rect_edges)?;
        let [a, b] = first.visible.first().copied().unwrap_or(first.endpoints);
        let tip = Vec2::new(a.x + (b.x - a.x) * dimension.fraction, a.y + (b.y - a.y) * dimension.fraction);
        Some(RectSectionLine { tip: self.transform.paper(tip.into()), placement: dimension.placement, first_side_mm, second_side_mm })
    }

    pub(super) fn corner_guides(&self, dimension: &DrawingDimension) -> [Option<[[f64; 2]; 2]>; 2] {
        dimension.anchors.each_ref().map(|anchor| {
            if anchor.kind != AnchorKind::RoundedCorner {
                return None;
            }
            let id = TopoId::parse(&anchor.id)?;
            Some(self.data.corners.get(&id)?.map(|point| self.transform.paper(point.into())))
        })
    }

    pub(super) fn layout_corner_guides(&self, dimension: &LinearDimension, guides: [Option<[[f64; 2]; 2]>; 2], strokes: &mut Vec<Stroke<'static>>) {
        for (to, ends) in dimension.anchors.into_iter().zip(guides) {
            for from in ends.into_iter().flatten() {
                strokes.push(Stroke {
                    element: DrawingElement::ExtensionLine,
                    geometry: Geometry::Line { from, to },
                    width_mm: self.ext_line.width_mm,
                    dash_mm: self.ext_line.dash_mm,
                    dash_phase_mm: 0.0,
                    round_caps: false,
                });
            }
        }
    }
}

/// Intersect the two straight sides beyond the points where they meet the arc.
fn corner_id(arc: TopoId, mut sides: [TopoId; 2]) -> TopoId {
    sides.sort_unstable();
    TopoId::derive("drawing.rounded_corner").id(arc).id(sides[0]).id(sides[1]).finish()
}

fn rounded_corner([[a, b], [c, d]]: [[Vec2; 2]; 2]) -> Option<(Vec2, [Vec2; 2])> {
    if b == d || parallel2d(a, b, c, d) {
        return None;
    }
    let t = orient2d_det(c, d, b) / (orient2d_det(c, d, a) - orient2d_det(c, d, b));
    let s = orient2d_det(a, b, d) / (orient2d_det(a, b, c) - orient2d_det(a, b, d));
    let point = Vec2::new(b.x + (b.x - a.x) * t, b.y + (b.y - a.y) * t);
    (t > 0.0 && s > 0.0 && point.x.is_finite() && point.y.is_finite()).then_some((point, [b, d]))
}

/// Marks the common ends of consecutive collinear dimensions when either span is too short for two arrows.
pub(super) fn chain_ends(lines: &[(DimensionView, DimensionLine)], min_inside_span_mm: f64) -> Vec<[DimensionEnd; 2]> {
    let key = |point: [f64; 2]| point.map(coordinate_key);
    let mut junctions = Vec::with_capacity(2 * lines.len());
    let mut origins = BTreeSet::new();
    let mut ends = vec![[DimensionEnd::Arrow; 2]; lines.len()];
    for (index, (view, line)) in lines.iter().enumerate() {
        if let Some(origin) = line.ordinate_origin() {
            ends[index][origin] =
                if origins.insert((*view, key(line.along), key(line.tips[origin]))) { DimensionEnd::Dot } else { DimensionEnd::SharedDot };
            continue;
        }
        for (end, tip) in line.tips.into_iter().enumerate() {
            junctions.push(((*view, key(line.along), key(tip)), end, index));
        }
    }
    junctions.sort_unstable();

    for matching in junctions.chunk_by(|a, b| a.0 == b.0) {
        if let [(_, 0, following), (_, 1, preceding)] = matching
            && lines[*preceding].1.span.min(lines[*following].1.span) < min_inside_span_mm
        {
            ends[*preceding][1] = DimensionEnd::Dot;
            ends[*following][0] = DimensionEnd::SharedDot;
        }
    }
    ends
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum LabelAxis {
    Normal { direction: [u64; 2], projection: u64 },
    Ray { vertex: [u64; 2], angle: u64 },
}

pub(super) struct AlignedLabel {
    view: DimensionView,
    axis: LabelAxis,
    level: f64,
    index: usize,
    side: f64,
}

impl AlignedLabel {
    pub(super) fn linear(view: DimensionView, line: &DimensionLine, index: usize) -> Self {
        let [dx, dy] = line.along;
        let [x, y] = line.tips[0];
        let projection = line.midpoint_projection();
        let axis = LabelAxis::Normal { direction: line.along.map(coordinate_key), projection: coordinate_key(projection) };
        Self { view, axis, level: x * -dy + y * dx, index, side: 0.0 }
    }

    pub(super) fn angular(view: DimensionView, line: &AngularLine, index: usize) -> Self {
        let axis = LabelAxis::Ray { vertex: line.center.map(coordinate_key), angle: coordinate_key(line.bisector_rad()) };
        Self { view, axis, level: line.radius_mm, index, side: 0.0 }
    }

    /// An ordinate number sits at the measured ray; stagger numbers sharing that extension.
    pub(super) fn angular_ordinate(view: DimensionView, center: [f64; 2], measured_rad: f64, radius_mm: f64, index: usize) -> Self {
        let angle = measured_rad.rem_euclid(std::f64::consts::TAU);
        let axis = LabelAxis::Ray { vertex: center.map(coordinate_key), angle: coordinate_key(angle) };
        Self { view, axis, level: radius_mm, index, side: 0.0 }
    }
}

/// Stagger only numbers that share a normal or a radial ray through their midpoints.
pub(super) fn stagger_sides(labels: &mut [AlignedLabel], max_gap: f64) -> impl Iterator<Item = (usize, f64)> {
    labels.sort_unstable_by(|a, b| a.view.cmp(&b.view).then(a.axis.cmp(&b.axis)).then(a.level.total_cmp(&b.level)).then(a.index.cmp(&b.index)));
    for group in labels.chunk_by_mut(|a, b| a.view == b.view && a.axis == b.axis) {
        for i in 1..group.len() {
            let gap = group[i].level - group[i - 1].level;
            if gap > 0.0 && gap <= max_gap {
                if group[i - 1].side == 0.0 {
                    group[i - 1].side = -1.0;
                }
                group[i].side = -group[i - 1].side;
            }
        }
    }
    labels.iter().map(|label| (label.index, label.side))
}

fn arc_fraction(arc: &ProjectedArc, point: Vec2) -> Option<f64> {
    use std::f64::consts::TAU;

    let projected = arc
        .visible
        .iter()
        .filter_map(|&[a, b]| {
            let (dx, dy) = (b.x - a.x, b.y - a.y);
            let length = libm::hypot(dx, dy);
            (length > 0.0).then(|| {
                let along = [dx / length, dy / length];
                let t = ((point.x - a.x) * along[0] + (point.y - a.y) * along[1]).clamp(0.0, length);
                let near = Vec2::new(a.x + along[0] * t, a.y + along[1] * t);
                (libm::hypot(near.x - point.x, near.y - point.y), near)
            })
        })
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map_or(point, |(_, near)| near);
    let (dx, dy) = (projected.x - arc.center.x, projected.y - arc.center.y);
    if (dx == 0.0 && dy == 0.0) || arc.sweep <= 0.0 || !dx.is_finite() || !dy.is_finite() {
        return None;
    }
    let offset = (libm::atan2(dy, dx) - arc.start).rem_euclid(TAU);
    if offset <= arc.sweep {
        Some(offset / arc.sweep)
    } else if libm::cos(offset) >= libm::cos(offset - arc.sweep) {
        Some(0.0)
    } else {
        Some(1.0)
    }
}

/// Direction of an edge's ray away from the angular vertex: towards its farther endpoint.
fn outward_ray(edge: &ProjectedStraightEdge, center: Vec2) -> Option<f64> {
    let [a, b] = edge.endpoints;
    let (da, db) = (libm::hypot(a.x - center.x, a.y - center.y), libm::hypot(b.x - center.x, b.y - center.y));
    let far = if da >= db { a } else { b };
    let (dx, dy) = (far.x - center.x, far.y - center.y);
    (libm::hypot(dx, dy) > 0.0).then(|| libm::atan2(dy, dx))
}

fn supports(kind: AnchorKind, [from, to]: [[f64; 2]; 2], direction: LinearDirection) -> bool {
    if kind != AnchorKind::Bend {
        return true;
    }
    match direction {
        LinearDirection::Horizontal => from[0] == to[0] && from[1] != to[1],
        LinearDirection::Vertical => from[1] == to[1] && from[0] != to[0],
        LinearDirection::Aligned => false,
    }
}

fn segments_axial_bounds(segments: &[[Vec2; 2]], origin: Vec2, dir: Vec2) -> Option<(f64, f64)> {
    let mut min_t = f64::INFINITY;
    let mut max_t = f64::NEG_INFINITY;
    for &[a, b] in segments {
        for p in [a, b] {
            let t = (p.x - origin.x) * dir.x + (p.y - origin.y) * dir.y;
            min_t = min_t.min(t);
            max_t = max_t.max(t);
        }
    }
    (min_t.is_finite() && max_t.is_finite()).then_some((min_t, max_t))
}

fn cylinder_axial_bounds(cyl: &ProjectedCylinder) -> Option<(f64, f64)> {
    let mut min_t = f64::INFINITY;
    let mut max_t = f64::NEG_INFINITY;
    for side in &cyl.visible_sides {
        if let Some((a, b)) = segments_axial_bounds(side, cyl.axis_origin, cyl.axis_dir) {
            min_t = min_t.min(a);
            max_t = max_t.max(b);
        }
    }
    (min_t.is_finite() && max_t.is_finite()).then_some((min_t, max_t))
}
