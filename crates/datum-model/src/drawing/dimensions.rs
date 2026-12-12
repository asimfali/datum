//! Associative dimensions on drawing views.

use std::collections::BTreeMap;

use datum_brep::{OrthographicProjection, ProjectedArc, ProjectedStraightEdge, TopoId};
use datum_drawing::dimension::{
    AngularLine, ArcLengthLine, DimensionEnd, DimensionLayout, DimensionLine, LinearDimension, LinearDirection, RadiusLine, RadiusStyle,
};
use datum_drawing::font::{FontFace, TextStyle};
use datum_drawing::pdf::{Geometry, Stroke};
use datum_drawing::sheet::{DimensionStyle, StandardTemplate};
use datum_math::{Vec2, orient2d_det, parallel2d};
use datum_ops::{Flat, FlatPiece};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub const METADATA_KEY: &str = "drawing.dimensions";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DimensionView {
    #[default]
    Flat,
    Front,
    Top,
    Left,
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
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AngularDimension {
    #[serde(default, skip_serializing_if = "DimensionView::is_flat")]
    pub view: DimensionView,
    pub edges: [String; 2],
    pub placement: [f64; 2],
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ArcLengthDimension {
    #[serde(default, skip_serializing_if = "DimensionView::is_flat")]
    pub view: DimensionView,
    pub arc: String,
    pub placement: [f64; 2],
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
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum DrawingAnnotation {
    Linear(DrawingDimension),
    Angular(AngularDimension),
    ArcLength(ArcLengthDimension),
    Radius(RadiusDimension),
}

impl DrawingAnnotation {
    pub fn view(&self) -> DimensionView {
        match self {
            Self::Linear(dimension) => dimension.view,
            Self::Angular(dimension) => dimension.view,
            Self::ArcLength(dimension) => dimension.view,
            Self::Radius(dimension) => dimension.view,
        }
    }

    pub fn placement(&self) -> [f64; 2] {
        match self {
            Self::Linear(dimension) => dimension.placement,
            Self::Angular(dimension) => dimension.placement,
            Self::ArcLength(dimension) => dimension.placement,
            Self::Radius(dimension) => dimension.placement,
        }
    }

    pub fn set_placement(&mut self, placement: [f64; 2]) {
        match self {
            Self::Linear(dimension) => dimension.placement = placement,
            Self::Angular(dimension) => dimension.placement = placement,
            Self::ArcLength(dimension) => dimension.placement = placement,
            Self::Radius(dimension) => dimension.placement = placement,
        }
    }
}

/// Selectable points and straight bend axes. Positions are in model or blank millimetres.
pub struct DimensionGeometry {
    targets: BTreeMap<(TopoId, AnchorKind), [[f64; 2]; 2]>,
    straight_edges: BTreeMap<TopoId, ProjectedStraightEdge>,
    arcs: BTreeMap<TopoId, ProjectedArc>,
    circles: Vec<(Vec2, f64)>,
    corners: BTreeMap<TopoId, [Vec2; 2]>,
    origin: [f64; 2],
    minimum: [f64; 2],
    scale: f64,
    style: DimensionStyle,
    width_mm: f64,
    text_style: TextStyle,
}

impl DimensionGeometry {
    pub(super) fn flat(flat: &Flat, origin: [f64; 2], scale: f64, template: &StandardTemplate, text_style: TextStyle) -> Self {
        let mut targets = BTreeMap::new();
        let mut corners = BTreeMap::new();
        let mut arcs = BTreeMap::new();
        let mut circles = Vec::new();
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
                let id = corner_id(flat.ids[index], [flat.ids[before], flat.ids[after]]);
                insert(id, AnchorKind::RoundedCorner, [point.into(); 2]);
                corners.insert(id, ends);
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
            targets,
            straight_edges,
            arcs: arcs.into_iter().filter_map(|(id, arc)| Some((id, arc?))).collect(),
            circles,
            corners,
            origin,
            minimum: [0.0; 2],
            scale,
            style: template.dimensions,
            width_mm: template.strokes_mm.thin,
            text_style: TextStyle { bold: template.dimensions.bold, ..text_style },
        }
    }

    pub(super) fn orthographic(
        projection: &mut OrthographicProjection,
        origin: [f64; 2],
        minimum: datum_math::Vec2,
        scale: f64,
        template: &StandardTemplate,
        text_style: TextStyle,
    ) -> Self {
        let mut targets: BTreeMap<_, _> = projection
            .vertices
            .iter()
            .map(|(id, p)| (id, AnchorKind::Vertex, p))
            .chain(projection.arc_centers.iter().map(|(id, p)| (id, AnchorKind::Center, p)))
            .map(|(&id, kind, &point)| ((id, kind), [point.into(); 2]))
            .collect();
        for (&id, points) in &projection.arc_tangencies {
            for (kind, point) in TANGENCIES.into_iter().zip(*points) {
                if let Some(point) = point {
                    targets.insert((id, kind), [point.into(); 2]);
                }
            }
        }
        let mut corners = BTreeMap::new();
        for (&id, &sides) in &projection.rounded_sides {
            if let Some((point, ends)) = rounded_corner(sides.map(|(_, points)| points)) {
                let id = corner_id(id, sides.map(|(side, _)| side));
                targets.insert((id, AnchorKind::RoundedCorner), [point.into(); 2]);
                corners.insert(id, ends);
            }
        }
        Self {
            targets,
            straight_edges: std::mem::take(&mut projection.straight_edges),
            arcs: std::mem::take(&mut projection.arcs),
            circles: projection.circles.clone(),
            corners,
            origin,
            minimum: minimum.into(),
            scale,
            style: template.dimensions,
            width_mm: template.strokes_mm.thin,
            text_style: TextStyle { bold: template.dimensions.bold, ..text_style },
        }
    }

    pub fn text_style(&self) -> &TextStyle {
        &self.text_style
    }

    pub(super) fn width_mm(&self) -> f64 {
        self.width_mm
    }

    pub(super) fn arrow_length_mm(&self) -> f64 {
        self.style.arrow_length_mm
    }

    pub(super) fn layout_lines(
        &self,
        line: &DimensionLine,
        ends: [DimensionEnd; 2],
        face: &FontFace,
        strokes: &mut Vec<Stroke<'static>>,
    ) -> DimensionLayout {
        line.layout(ends, self.style, self.width_mm, &self.text_style, face, strokes)
    }

    pub(super) fn layout_angle(&self, line: &AngularLine, face: &FontFace, strokes: &mut Vec<Stroke<'static>>) -> DimensionLayout {
        line.layout(self.style, self.width_mm, &self.text_style, face, strokes)
    }

    pub(super) fn layout_arc_length(&self, line: &ArcLengthLine, face: &FontFace, strokes: &mut Vec<Stroke<'static>>) -> DimensionLayout {
        line.layout(self.style, self.width_mm, &self.text_style, face, strokes)
    }

    pub fn arc_targets(&self) -> impl Iterator<Item = (TopoId, Geometry)> + '_ {
        self.arcs.iter().flat_map(|(&id, arc)| {
            let exact = arc.visible.is_empty().then(|| Geometry::Arc {
                center: self.sheet_point(arc.center.into()),
                radius_mm: arc.radius / self.scale,
                start_rad: arc.start,
                sweep_rad: arc.sweep,
            });
            let visible = arc.visible.iter().map(|segment| {
                let [from, to] = segment.map(|point| self.sheet_point(point.into()));
                Geometry::Line { from, to }
            });
            exact.into_iter().chain(visible).map(move |geometry| (id, geometry))
        })
    }

    pub(super) fn resolve_arc_length(&self, dimension: &ArcLengthDimension) -> Option<ArcLengthLine> {
        let arc = self.arcs.get(&TopoId::parse(&dimension.arc)?)?;
        let center = self.sheet_point(arc.center.into());
        let [dx, dy] = std::array::from_fn(|i| dimension.placement[i] - center[i]);
        let radius_mm = libm::hypot(dx, dy);
        let source_radius_mm = arc.radius / self.scale;
        let nominal_mm = arc.radius * arc.sweep;
        if radius_mm == 0.0 || radius_mm == source_radius_mm || !(radius_mm * arc.sweep).is_finite() || !nominal_mm.is_finite() || nominal_mm <= 0.0 {
            return None;
        }
        let concentric = self.arcs.values().any(|other| other.center == arc.center && other.radius != arc.radius)
            || self.circles.iter().any(|&(center, radius)| center == arc.center && radius != arc.radius);
        Some(ArcLengthLine { center, radius_mm, source_radius_mm, start_rad: arc.start, sweep_rad: arc.sweep, nominal_mm, concentric })
    }

    pub(super) fn layout_radius(&self, line: &RadiusLine, face: &FontFace, strokes: &mut Vec<Stroke<'static>>) -> DimensionLayout {
        line.layout(self.style, self.width_mm, &self.text_style, face, strokes)
    }

    /// Selects a ray through the visible portion nearest the pointer.
    pub fn radius_fraction(&self, id: TopoId, point: [f64; 2]) -> Option<f64> {
        let arc = self.arcs.get(&id)?;
        let local = std::array::from_fn(|i| (point[i] - self.origin[i]) * self.scale + self.minimum[i]);
        arc_fraction(arc, local.into())
    }

    pub(super) fn resolve_radius(&self, dimension: &RadiusDimension) -> Option<RadiusLine> {
        let arc = self.arcs.get(&TopoId::parse(&dimension.arc)?)?;
        let radius_mm = arc.radius / self.scale;
        if !(0.0..=1.0).contains(&dimension.fraction)
            || !dimension.placement.iter().all(|x| x.is_finite())
            || !(radius_mm.is_finite() && radius_mm > 0.0)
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
            center: self.sheet_point(arc.center.into()),
            radius_mm,
            direction: [cos, sin],
            placement: dimension.placement,
            nominal_mm: arc.radius,
            line_style: dimension.line_style,
        })
    }

    fn sheet_point(&self, [x, y]: [f64; 2]) -> [f64; 2] {
        [self.origin[0] + (x - self.minimum[0]) / self.scale, self.origin[1] + (y - self.minimum[1]) / self.scale]
    }

    pub fn targets(&self, direction: LinearDirection) -> impl Iterator<Item = (TopoId, AnchorKind, [[f64; 2]; 2])> + '_ {
        self.targets
            .iter()
            .filter(move |&(&(_, kind), &points)| supports(kind, points, direction))
            .map(|(&(id, kind), &points)| (id, kind, points.map(|p| self.sheet_point(p))))
    }

    pub fn angular_targets(&self) -> impl Iterator<Item = (TopoId, [[f64; 2]; 2])> + '_ {
        self.straight_edges
            .iter()
            .flat_map(move |(&id, edge)| edge.visible.iter().map(move |segment| (id, segment.map(|p| self.sheet_point(p.into())))))
    }

    fn angular_lines(&self, edges: &[String; 2]) -> Option<[&ProjectedStraightEdge; 2]> {
        let [a, b] = edges.each_ref().map(|id| self.straight_edges.get(&TopoId::parse(id)?));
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
        let origin = self.sheet_point(center.into());
        let [dx, dy] = std::array::from_fn(|i| dimension.placement[i] - origin[i]);
        let radius_mm = libm::hypot(dx, dy);
        if radius_mm == 0.0 || !(radius_mm * PI).is_finite() {
            return None;
        }
        let mut rays: [(f64, usize); 4] = std::array::from_fn(|index| {
            let edge = index / 2;
            let [from, to] = edges[edge].endpoints;
            let angle = libm::atan2(to.y - from.y, to.x - from.x) + (index % 2) as f64 * PI;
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
        let extensions_from = [start, end].map(|ray| {
            let (angle, edge) = rays[ray];
            let (sin, cos) = libm::sincos(angle);
            edges[edge]
                .visible
                .iter()
                .map(|segment| {
                    let [a, b] = segment.map(|p| ((p.x - center.x) * cos + (p.y - center.y) * sin) / self.scale);
                    radius_mm.clamp(a.min(b), a.max(b)).max(0.0)
                })
                .min_by(|a, b| (a - radius_mm).abs().total_cmp(&(b - radius_mm).abs()))
                .unwrap_or_default()
        });
        Some(AngularLine { center: origin, radius_mm, start_rad, sweep_rad, extensions_from })
    }

    pub fn resolve(&self, dimension: &DrawingDimension) -> Option<LinearDimension> {
        if !dimension.placement.iter().all(|value| value.is_finite()) {
            return None;
        }
        let [a, b] = dimension.anchors.each_ref().map(|anchor| {
            let &points = self.targets.get(&(TopoId::parse(&anchor.id)?, anchor.kind))?;
            supports(anchor.kind, points, dimension.direction).then_some(points)
        });
        let [a, b] = [a?, b?];
        let anchors = match dimension.direction {
            LinearDirection::Aligned => [a[0], b[0]],
            direction => {
                let across = usize::from(direction == LinearDirection::Horizontal);
                let offset = (dimension.placement[across] - self.origin[across]) * self.scale + self.minimum[across];
                let pick = |[start, end]: [[f64; 2]; 2]| {
                    let mut point = start;
                    point[across] = offset.clamp(start[across].min(end[across]), start[across].max(end[across]));
                    point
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
        if nominal_mm == 0.0 || !nominal_mm.is_finite() {
            return None;
        }
        Some(LinearDimension {
            anchors: anchors.map(|p| self.sheet_point(p)),
            direction: dimension.direction,
            placement: dimension.placement,
            nominal_mm,
        })
    }

    pub(super) fn corner_guides(&self, dimension: &DrawingDimension) -> [Option<[[f64; 2]; 2]>; 2] {
        dimension.anchors.each_ref().map(|anchor| {
            if anchor.kind != AnchorKind::RoundedCorner {
                return None;
            }
            let id = TopoId::parse(&anchor.id)?;
            Some(self.corners.get(&id)?.map(|point| self.sheet_point(point.into())))
        })
    }

    pub(super) fn layout_corner_guides(&self, dimension: &LinearDimension, guides: [Option<[[f64; 2]; 2]>; 2], strokes: &mut Vec<Stroke<'static>>) {
        for (to, ends) in dimension.anchors.into_iter().zip(guides) {
            for from in ends.into_iter().flatten() {
                strokes.push(Stroke {
                    geometry: Geometry::Line { from, to },
                    width_mm: self.width_mm,
                    dash_mm: &[],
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
pub(super) fn chain_ends(lines: &[(DimensionView, DimensionLine)], arrow_length_mm: f64) -> Vec<[DimensionEnd; 2]> {
    let key = |point: [f64; 2]| point.map(|coordinate| if coordinate == 0.0 { 0 } else { coordinate.to_bits() });
    let mut junctions = Vec::with_capacity(2 * lines.len());
    for (index, (view, line)) in lines.iter().enumerate() {
        for (end, tip) in line.tips.into_iter().enumerate() {
            junctions.push(((*view, key(line.along), key(tip)), end, index));
        }
    }
    junctions.sort_unstable();

    let mut ends = vec![[DimensionEnd::Arrow; 2]; lines.len()];
    for matching in junctions.chunk_by(|a, b| a.0 == b.0) {
        if let [(_, 0, following), (_, 1, preceding)] = matching
            && lines[*preceding].1.span.min(lines[*following].1.span) < 2.0 * arrow_length_mm
        {
            ends[*preceding][1] = DimensionEnd::Dot;
            ends[*following][0] = DimensionEnd::SharedDot;
        }
    }
    ends
}

/// Preferred sides of the midpoint for nearby parallel numbers (GOST 2.307-2011, figure 31).
pub(super) fn stagger_sides(lines: &[(DimensionView, DimensionLine)], text_height_mm: f64) -> Vec<f64> {
    let mut positions: Vec<_> = lines
        .iter()
        .enumerate()
        .map(|(index, (view, line))| {
            let [dx, dy] = line.along;
            let [x, y] = line.tips[0];
            let start = x * dx + y * dy;
            (*view, x * -dy + y * dx, start, start + line.span, index)
        })
        .collect();
    positions.sort_unstable_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)).then(a.2.total_cmp(&b.2)).then(a.4.cmp(&b.4)));

    let max_gap = 3.0 * text_height_mm;
    let mut sides = vec![0.0; lines.len()];
    for (position, &(view, level, start, end, index)) in positions.iter().enumerate() {
        let neighbor = positions[..position]
            .iter()
            .rev()
            .take_while(|other| other.0 == view && level - other.1 <= max_gap)
            .find(|other| other.1 < level && other.2 < end && start < other.3 && lines[other.4].1.along == lines[index].1.along);
        if let Some(&(_, _, _, _, neighbor)) = neighbor {
            if sides[neighbor] == 0.0 {
                sides[neighbor] = -1.0;
            }
            sides[index] = -sides[neighbor];
        }
    }
    sides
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
