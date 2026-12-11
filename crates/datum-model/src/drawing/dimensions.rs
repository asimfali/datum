//! Associative linear dimensions on drawing views.

use std::collections::BTreeMap;

use datum_brep::{OrthographicProjection, TopoId};
use datum_drawing::dimension::{DimensionEnd, DimensionLayout, DimensionLine, LinearDimension, LinearDirection};
use datum_drawing::font::{FontFace, TextStyle};
use datum_drawing::pdf::Stroke;
use datum_drawing::sheet::{DimensionStyle, StandardTemplate};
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
}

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

/// Selectable points and straight bend axes. Positions are in model or blank millimetres.
pub struct DimensionGeometry {
    targets: BTreeMap<(TopoId, AnchorKind), [[f64; 2]; 2]>,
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
                FlatPiece::Arc { center, .. } | FlatPiece::Circle { center, .. } => {
                    insert(id, AnchorKind::Center, [center.into(); 2]);
                }
                _ => {}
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
        let targets = targets.into_iter().filter_map(|(key, points)| Some((key, points?))).collect();
        Self {
            targets,
            origin,
            minimum: [0.0; 2],
            scale,
            style: template.dimensions,
            width_mm: template.strokes_mm.thin,
            text_style: TextStyle { bold: template.dimensions.bold, ..text_style },
        }
    }

    pub(super) fn orthographic(
        projection: &OrthographicProjection,
        origin: [f64; 2],
        minimum: datum_math::Vec2,
        scale: f64,
        template: &StandardTemplate,
        text_style: TextStyle,
    ) -> Self {
        let targets = projection
            .vertices
            .iter()
            .map(|(id, p)| (id, AnchorKind::Vertex, p))
            .chain(projection.arc_centers.iter().map(|(id, p)| (id, AnchorKind::Center, p)))
            .map(|(&id, kind, &point)| ((id, kind), [point.into(); 2]))
            .collect();
        Self {
            targets,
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

    fn sheet_point(&self, [x, y]: [f64; 2]) -> [f64; 2] {
        [self.origin[0] + (x - self.minimum[0]) / self.scale, self.origin[1] + (y - self.minimum[1]) / self.scale]
    }

    pub fn targets(&self, direction: LinearDirection) -> impl Iterator<Item = (TopoId, AnchorKind, [[f64; 2]; 2])> + '_ {
        self.targets
            .iter()
            .filter(move |&(&(_, kind), &points)| supports(kind, points, direction))
            .map(|(&(id, kind), &points)| (id, kind, points.map(|p| self.sheet_point(p))))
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
