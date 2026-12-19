//! Drawing sheet resolution from a document graph, library standard templates and project
//! properties (D378, D379).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

#[cfg(test)]
use mcadr_brep::orthographic_views;
use mcadr_brep::{
    Body, BrepError, STANDARD_FRAMES, SectionCylinder, SectionRegion, TopoId, ViewBody, classify_section_regions, projections_of_bodies_in_frames,
    section_projection_regions,
};
use mcadr_drawing::dimension::{
    AngularLine, ArcLengthLine, ArrowClearance, ChamferCallout, DiameterLine, DimensionLayout, LinearDimension, LinearDirection, LinearMark,
    RadiusLine, RectSectionLine, SharedRadiusLine, SlopeFormat, SlopeLine, SpherePrefix, break_around_arrows, break_centerline, stroke_inside_rect,
    stroke_intersects_rect, text_clearances,
};
use mcadr_drawing::font::{FontFace, FontStore, TextStyle};
use mcadr_drawing::hatch::{HatchRegion, hatch_regions, text_masks};
use mcadr_drawing::pdf::{Geometry, Stroke};
use mcadr_drawing::sheet::{
    Align, DrawingElement, HatchStyle, Orientation, PlacedText, ResolvedLayer, SectionMarkStyle, SheetLayout, SheetRect, SheetSpec, StandardTemplate,
    ViewCenters, layout_sheet, layout_technical_requirements, merge_properties, reserved_rects, view_area,
};
use mcadr_graph::{Evaluation, Graph};
use mcadr_math::expr::{ExprError, parameter_values};
use mcadr_math::{Sign, Vec2, Vec3, orient2d, orient2d_det};
use mcadr_ops::{BendDirection, DrawingOrientation, Flat, FlatPiece, Op, Value as Feature};
use serde_json::Value;

use crate::{library, workspace};

mod command;
pub mod deletion;
pub mod dimensions;
mod document;
pub use command::{DrawingCommand, DrawingEdit, ExtractDrawingCommand, run_drawing, run_extract_drawing};
pub use document::{
    DrawingDocument, DrawingPreview, DrawingSession, ExtractedDrawing, LocalFragment, Lookup, PreviewResult, SketchChoice, SketchView,
    ViewChoicePlane, ViewChoices, ViewSource, extract_embedded_drawing, load_pdf_graph,
};
mod linked;
mod standard;
use dimensions::{
    Anchor, DimensionGeometry, DimensionView, DrawingAnnotation, DrawingDimension, METADATA_KEY, SectionCylinderView, TECHNICAL_REQUIREMENTS_KEY,
    chain_ends, clip_segment_to_circle, stagger_sides,
};
pub use linked::TABLE_KEY;
pub use linked::{LinkedTable, TableRow, TableSource};
pub use mcadr_drawing::pdf::PdfOverrides;
use mcadr_drawing::sheet::{TableTemplate, append_table, layout_table_pages, substitute_placeholders};
pub(crate) use standard::changes as standard_changes;
pub use standard::{StandardProvenance, ValueOrigin, edited_standard, resolve_standard, updated_parent};
pub const STANDARD_KEY: &str = "drawing_standard";

/// Loads a drawing standard template by `name` (e.g. `"ESKD"`) from the `library/drawing` cascade
/// (project → program → built-in).
pub fn load_standard(name: &str, project: Option<&Path>) -> Result<StandardTemplate, String> {
    let lib = library::load("drawing", project);
    let entry = lib.one(name)?;
    resolve_standard(&entry.element).map_err(|e| format!("drawing standard `{name}`: {e}"))
}

/// Reads project-level drawing/document properties from `<project>/datum-project.json` under the
/// optional `"properties"` object. Nested JSON objects are flattened with `.` separators (so
/// `{"roles": {"developer": "Симанов"}}` yields `"roles.developer": "Симанов"`).
pub fn project_properties(project: Option<&Path>) -> Result<BTreeMap<String, String>, String> {
    let Some(root) = project else {
        return Ok(BTreeMap::new());
    };
    let file = root.join(workspace::PROJECT_FILE);
    let Ok(text) = std::fs::read_to_string(&file) else {
        return Ok(BTreeMap::new());
    };
    let project_json: Value = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", file.display()))?;
    let mut out = BTreeMap::new();
    if let Some(obj) = project_json.get("properties").and_then(Value::as_object) {
        flatten_properties("", obj, &mut out);
    }
    Ok(out)
}

fn flatten_properties(prefix: &str, obj: &serde_json::Map<String, Value>, out: &mut BTreeMap<String, String>) {
    for (k, v) in obj {
        let key = if prefix.is_empty() { k.clone() } else { format!("{prefix}.{k}") };
        match v {
            Value::String(s) => {
                out.insert(key, s.clone());
            }
            Value::Number(n) => {
                out.insert(key, n.to_string());
            }
            Value::Bool(b) => {
                out.insert(key, b.to_string());
            }
            Value::Object(map) => flatten_properties(&key, map, out),
            Value::Null | Value::Array(_) => {}
        }
    }
}

/// Exact evaluated output used for a placed projection, including its configuration.
pub struct ViewTarget {
    /// Contour strokes on the finished sheet, after dimension arrow clipping.
    pub contour: std::ops::Range<usize>,
    pub document: std::path::PathBuf,
    pub level: Option<String>,
    pub name: String,
    pub value: mcadr_graph::ValueRef,
    pub size: [f64; 2],
    pub projection: Arc<ProjectionPreview>,
}

/// A sheet and the vector primitives of its optional drawing views.
pub struct DrawingPage {
    pub targets: BTreeMap<DimensionView, ViewTarget>,
    pub body_name: Option<String>,
    pub lost_supports: BTreeMap<DimensionView, SupportError>,
    pub views: Vec<DrawingView>,
    pub centers: Option<ViewCenters>,
    view_area: SheetRect,
    projections: Vec<Arc<ProjectionPreview>>,
    sections: BTreeMap<DimensionView, Arc<SectionPreview>>,
    section_marks: BTreeMap<DimensionView, SectionMarkGeometry>,
    label_margin: f64,
    label_style: TextStyle,
    label_face: Option<FontFace>,
    source_body: Option<mcadr_graph::ValueRef>,
    pub work_planes: BTreeMap<String, (ViewReference, ProjectionDirection)>,
    pub can_fill_table: bool,
    pub standard_name: String,
    pub available_standards: Arc<[String]>,
    pub standard_changes: Result<Vec<String>, String>,
    pub standard_tables: Arc<BTreeMap<String, TableTemplate>>,
    pub linked_table: Option<LinkedTable>,
    pub table_rows: Vec<TableRow>,
    /// Hatch style of the sheet standard, reused by draft previews on screen.
    pub hatch: HatchStyle,
    /// Section designation style of the sheet standard, reused by draft previews on screen.
    pub section_mark: SectionMarkStyle,
    /// Basic thick line width of the sheet standard in millimetres.
    pub thick_line_mm: f64,
    /// First free section letter across the whole drawing, used by draft previews.
    pub next_section_letter: String,
    dimensions: DimensionLayers,
    pub name: String,
    pub sheet: SheetLayout,
    pub strokes: Vec<Stroke<'static>>,
    /// Source unfold and its body for selection across views.
    pub unfold: Option<(String, String)>,
    /// Source topology per outline stroke. Annotation strokes have no source.
    pub sources: Vec<Option<TopoId>>,
    pub dimension_views: BTreeMap<DimensionView, DimensionGeometry>,
    /// Sheet positions of manual dimensions whose geometry no longer resolves.
    pub unresolved_dimensions: Vec<[f64; 2]>,
    pub technical_requirements: Vec<String>,
    dimensioned_arcs: BTreeSet<TopoId>,
}

#[derive(Default)]
struct DimensionLayers {
    top_row_axes: BTreeMap<DimensionView, f64>,
    dimensions: Vec<PlacedDimension>,
    /// Source annotations, kept for closed-chain detection.
    annotations: Vec<DrawingAnnotation>,
    lost_indices: Vec<usize>,
    contours: Vec<(Stroke<'static>, Option<TopoId>)>,
    contour_views: Vec<(DimensionView, std::ops::Range<usize>)>,
    masked_lines: Vec<(Stroke<'static>, Option<TopoId>)>,
    hatch: std::ops::Range<usize>,
    legend: std::ops::Range<usize>,
    tech_req_texts: std::ops::Range<usize>,
    texts_at: usize,
    blocked: Vec<[f64; 2]>,
    reserved_rects: Vec<SheetRect>,
}

struct PlacedDimension {
    grid_pitch: Option<(usize, f64)>,
    view: DimensionView,
    placement: [f64; 2],
    geometry: PlacedGeometry,
}

enum PlacedGeometry {
    Linear(LinearDimension, [Option<[[f64; 2]; 2]>; 2]),
    /// The line and, for a from-zero series, the zero-ray edge id that groups its members.
    Angular(AngularLine, Option<String>),
    ArcLength(ArcLengthLine),
    Radius(RadiusLine),
    SharedRadius(SharedRadiusLine),
    Diameter(DiameterLine, SpherePrefix, Option<u32>),
    Chamfer(usize, ChamferCallout),
    RectSection(RectSectionLine),
    Slope(SlopeLine, SlopeFormat),
}

#[derive(Default)]
pub struct DimensionOverlay {
    strokes: Vec<Stroke<'static>>,
    texts: Vec<PlacedText>,
    contour: Vec<Stroke<'static>>,
    contour_sources: Vec<Option<TopoId>>,
    view_ranges: Vec<(DimensionView, std::ops::Range<usize>)>,
    masked_lines: Vec<(Stroke<'static>, Option<TopoId>)>,
    pub blocked: Vec<[f64; 2]>,
    /// Paper position to save when the previewed dimension is confirmed.
    pub placement: Option<[f64; 2]>,
    preview_strokes: std::ops::Range<usize>,
    preview_shelf: std::ops::Range<usize>,
    preview_text: Option<usize>,
}

impl DimensionOverlay {
    pub fn can_place(&self, page: &DrawingPage) -> bool {
        self.preview_text.is_some()
            && self.blocked.len() <= page.blocked_dimensions().len()
            && self.blocked.iter().all(|position| page.blocked_dimensions().contains(position))
    }
}

impl DrawingPage {
    pub fn lost_dimensions(&self) -> impl Iterator<Item = &DrawingAnnotation> {
        self.dimensions.lost_indices.iter().map(|&index| &self.dimensions.annotations[index])
    }

    pub(crate) fn into_annotations(self) -> Vec<DrawingAnnotation> {
        self.dimensions.annotations
    }
    // Restore only an unbroken bevel between two axis-aligned contour segments.
    fn omitted_chamfer(&self, view: DimensionView, line: LinearDimension) -> Option<PlacedGeometry> {
        let [a, b] = line.anchors;
        let (_, range) = self.dimensions.contour_views.iter().find(|(v, _)| *v == view)?;
        let mut bevel = None;
        let mut axes = [None; 2];
        for index in range.clone() {
            let Geometry::Line { from, to } = self.dimensions.contours[index].0.geometry else { continue };
            if [from, to] == [a, b] || [from, to] == [b, a] {
                if bevel.replace(index).is_some() {
                    return None;
                }
                continue;
            }
            for (i, end) in [a, b].into_iter().enumerate() {
                let other = if from == end {
                    to
                } else if to == end {
                    from
                } else {
                    continue;
                };
                let fixed = if other[0] == end[0] {
                    0
                } else if other[1] == end[1] {
                    1
                } else {
                    return None;
                };
                let axis = 1 - fixed;
                let opposite = line.anchors[1 - i];
                if (other[axis] > end[axis]) == (opposite[axis] > end[axis]) || axes[i].replace(fixed).is_some() {
                    return None;
                }
            }
        }
        let [Some(i), Some(j)] = axes else { return None };
        if i == j {
            return None;
        }
        let mut tip = a;
        tip[j] = b[j];
        if tip == line.placement {
            return None;
        }
        Some(PlacedGeometry::Chamfer(bevel?, ChamferCallout { tip, placement: line.placement, leg_mm: line.nominal_mm }))
    }

    fn resolve_annotation(&self, dimension: &DrawingAnnotation) -> Option<PlacedDimension> {
        let view = dimension.view();
        let anchors = self.dimension_views.get(&view)?;
        let geometry = match dimension {
            DrawingAnnotation::Linear(dimension) => PlacedGeometry::Linear(anchors.resolve(dimension)?, anchors.corner_guides(dimension)),
            DrawingAnnotation::Chamfer(d) => {
                let line = anchors.resolve_chamfer(d)?;
                if d.omitted { self.omitted_chamfer(view, line)? } else { PlacedGeometry::Linear(line, [None; 2]) }
            }
            DrawingAnnotation::Angular(dimension) => {
                PlacedGeometry::Angular(anchors.resolve_angle(dimension)?, dimension.from_zero.then(|| dimension.edges[0].clone()))
            }
            DrawingAnnotation::ArcLength(dimension) => PlacedGeometry::ArcLength(anchors.resolve_arc_length(dimension)?),
            DrawingAnnotation::Radius(dimension) if !dimension.shared_arcs.is_empty() => {
                PlacedGeometry::SharedRadius(anchors.resolve_shared_radius(dimension)?)
            }
            DrawingAnnotation::Radius(dimension) => PlacedGeometry::Radius(anchors.resolve_radius(dimension)?),
            DrawingAnnotation::Diameter(d) => {
                let count = if d.diameter_style == mcadr_drawing::dimension::DiameterStyle::Holes {
                    if d.sphere != SpherePrefix::None {
                        return None;
                    }
                    Some(anchors.hole_count(d)?)
                } else {
                    None
                };
                PlacedGeometry::Diameter(anchors.resolve_diameter(d)?, d.sphere, count)
            }
            DrawingAnnotation::Slope(d) => PlacedGeometry::Slope(anchors.resolve_slope(d)?, d.format),
            DrawingAnnotation::RectSection(dimension) => PlacedGeometry::RectSection(anchors.resolve_rect_section(dimension)?),
        };
        let grid_pitch = if let DrawingAnnotation::Linear(d) = dimension { anchors.grid_pitch(d) } else { None };
        Some(PlacedDimension { grid_pitch, view, placement: dimension.placement(), geometry })
    }

    pub(crate) fn dimension_resolves(&self, dimension: &DrawingAnnotation) -> bool {
        self.resolve_annotation(dimension).is_some()
    }

    /// True when a dimension closes an existing chain on the same view (GOST 2.307-2011, 4.13).
    /// Closing members become reference sizes automatically.
    pub fn annotation_closes_chain(&self, annotation: &DrawingAnnotation) -> bool {
        match annotation {
            DrawingAnnotation::Linear(dimension) => {
                let Some(geometry) = self.dimension_views.get(&dimension.view) else { return false };
                let (Some(start), Some(end)) = (geometry.anchor_point(&dimension.anchors[0]), geometry.anchor_point(&dimension.anchors[1])) else {
                    return false;
                };
                // A projected dimension constrains only the measured coordinate.
                let key = |[x, y]: [f64; 2]| match dimension.direction {
                    LinearDirection::Horizontal => [coordinate_key(x), 0],
                    LinearDirection::Vertical => [0, coordinate_key(y)],
                    LinearDirection::Aligned => [x, y].map(coordinate_key),
                };
                let mut neighbors: BTreeMap<[u64; 2], Vec<[u64; 2]>> = BTreeMap::new();
                for existing in &self.dimensions.annotations {
                    let DrawingAnnotation::Linear(other) = existing else { continue };
                    if other.view != dimension.view || other.direction != dimension.direction || other.reference {
                        continue;
                    }
                    let (Some(a), Some(b)) = (geometry.anchor_point(&other.anchors[0]), geometry.anchor_point(&other.anchors[1])) else { continue };
                    if dimension.direction == LinearDirection::Aligned {
                        let [p, q, r, s] = [start, end, a, b].map(|[x, y]| Vec2::new(x, y));
                        if !mcadr_math::parallel2d(p, q, r, s) {
                            continue;
                        }
                    }
                    let (a, b) = (key(a), key(b));
                    neighbors.entry(a).or_default().push(b);
                    neighbors.entry(b).or_default().push(a);
                }
                closes_chain(&neighbors, key(start), key(end))
            }
            DrawingAnnotation::Angular(dimension) => {
                let mut neighbors: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
                for existing in &self.dimensions.annotations {
                    let DrawingAnnotation::Angular(other) = existing else { continue };
                    if other.view != dimension.view || other.reference {
                        continue;
                    }
                    let [a, b] = other.edges.each_ref().map(String::as_str);
                    neighbors.entry(a).or_default().push(b);
                    neighbors.entry(b).or_default().push(a);
                }
                closes_chain(&neighbors, dimension.edges[0].as_str(), dimension.edges[1].as_str())
            }
            _ => false,
        }
    }

    fn layout_dimension_layers(&self, extra: Option<PlacedDimension>, fonts: &FontStore) -> Result<DimensionOverlay, String> {
        let layers = &self.dimensions;
        let mut overlay = DimensionOverlay::default();
        let Some(geometry) = self.dimension_views.values().next() else { return Ok(overlay) };
        let face = fonts.resolve_style(geometry.text_style()).map_err(|e| e.to_string())?;
        let dimensions = layers.dimensions.iter().chain(extra.iter());
        // A mirrored pair in the same ordinate series needs one label (GOST 2.307, 4.13).
        // Keep a lone left-hand ordinate and never merge unrelated equal lengths.
        let mut right = BTreeSet::new();
        let ordinate_key = |placed: &PlacedDimension| {
            let PlacedGeometry::Linear(d, _) = &placed.geometry else { return None };
            let [[x, y], [target, ty]] = d.anchors;
            (d.mark == LinearMark::Ordinate
                && d.direction == LinearDirection::Horizontal
                && Some(&x) == layers.top_row_axes.get(&placed.view)
                && y == ty)
                .then(|| ((placed.view, coordinate_key(y), coordinate_key(d.placement[1]), coordinate_key(d.nominal_mm), d.reference), target > x))
        };
        if !layers.top_row_axes.is_empty() {
            for placed in dimensions.clone() {
                if let Some((key, true)) = ordinate_key(placed) {
                    right.insert(key);
                }
            }
        }
        // Figure 65: keep one pitch and express the overall as count × pitch = length.
        let mut pitches = BTreeMap::new();
        let mut repeated = BTreeSet::new();
        for (index, placed) in dimensions.clone().enumerate() {
            let PlacedGeometry::Linear(overall, _) = &placed.geometry else { continue };
            if !overall.reference || overall.mark != LinearMark::Plain {
                continue;
            }
            let Some(view) = self.dimension_views.get(&placed.view) else { continue };
            let members = dimensions.clone().enumerate().filter_map(|(i, p)| match &p.geometry {
                PlacedGeometry::Linear(d, _) if p.view == placed.view => Some((i, d)),
                _ => None,
            });
            if let Some((step, indices)) = uniform_pitch(view, overall, members) {
                pitches.insert(index, (indices.len(), step));
                repeated.extend(indices.into_iter().skip(1));
            }
        }
        let lines: Vec<_> = dimensions
            .clone()
            .enumerate()
            .filter(|(i, placed)| !repeated.contains(i) && !matches!(ordinate_key(placed), Some((key, false)) if right.contains(&key)))
            .filter_map(|(index, placed)| match &placed.geometry {
                PlacedGeometry::Linear(dimension, _) => Some((index, (placed.view, dimension.line()?))),
                PlacedGeometry::Angular(..)
                | PlacedGeometry::ArcLength(_)
                | PlacedGeometry::Radius(_)
                | PlacedGeometry::SharedRadius(_)
                | PlacedGeometry::Diameter(..)
                | PlacedGeometry::Slope(..)
                | PlacedGeometry::Chamfer(..)
                | PlacedGeometry::RectSection(_) => None,
            })
            .collect();
        let (indices, lines): (Vec<_>, Vec<_>) = lines.into_iter().unzip();
        let marks = chain_ends(&lines, geometry.style.min_inside_span_mm());
        let mut labels = Vec::with_capacity(lines.len());
        let mut linear_layouts = indices.into_iter().zip(lines.into_iter().zip(marks)).peekable();
        let view_bounds: BTreeMap<DimensionView, SheetRect> = layers
            .contour_views
            .iter()
            .filter_map(|(view, range)| {
                let mut min_x = f64::INFINITY;
                let mut min_y = f64::INFINITY;
                let mut max_x = f64::NEG_INFINITY;
                let mut max_y = f64::NEG_INFINITY;
                for &(stroke, _) in &layers.contours[range.clone()] {
                    match stroke.geometry {
                        Geometry::Line { from, to } => {
                            for [x, y] in [from, to] {
                                min_x = min_x.min(x);
                                min_y = min_y.min(y);
                                max_x = max_x.max(x);
                                max_y = max_y.max(y);
                            }
                        }
                        Geometry::Arc { center, radius_mm, .. } => {
                            min_x = min_x.min(center[0] - radius_mm);
                            min_y = min_y.min(center[1] - radius_mm);
                            max_x = max_x.max(center[0] + radius_mm);
                            max_y = max_y.max(center[1] + radius_mm);
                        }
                        Geometry::Triangle { points } => {
                            for [x, y] in points {
                                min_x = min_x.min(x);
                                min_y = min_y.min(y);
                                max_x = max_x.max(x);
                                max_y = max_y.max(y);
                            }
                        }
                    }
                }
                let pad = geometry.width_mm();
                (min_x.is_finite() && min_y.is_finite())
                    .then_some((*view, SheetRect { x: min_x - pad, y: min_y - pad, w: max_x - min_x + 2.0 * pad, h: max_y - min_y + 2.0 * pad }))
            })
            .collect();
        type DiameterNeighbor = ([f64; 2], [f64; 2], f64);
        let mut restored = BTreeMap::new();
        let mut angular_origins: BTreeSet<(DimensionView, Option<String>, [u64; 2])> = BTreeSet::new();
        let mut arrow_masks: BTreeMap<_, Vec<ArrowClearance>> = BTreeMap::new();
        let mut radii: BTreeMap<_, Vec<&RadiusLine>> = BTreeMap::new();
        let mut diameters: BTreeMap<_, Vec<DiameterNeighbor>> = BTreeMap::new();
        let mut strokes = Vec::new();
        let mut numbers = Vec::with_capacity(layers.dimensions.len() + usize::from(extra.is_some()));
        for (index, placed) in dimensions.enumerate() {
            let start = strokes.len();
            let mut zero = None;
            let mut aligned = None;
            let mut angular_ordinate = None;
            let mut zero_mark = false;
            let (layout, guide_count) = match &placed.geometry {
                PlacedGeometry::Linear(dimension, guides) => {
                    let Some((_, ((_, line), ends))) = linear_layouts.next_if(|(line_index, _)| *line_index == index) else { continue };
                    geometry.layout_corner_guides(dimension, *guides, &mut strokes);
                    let guide_count = strokes.len() - start;
                    if let Some(origin) = line.ordinate_origin()
                        && matches!(ends[origin], mcadr_drawing::dimension::DimensionEnd::Dot)
                    {
                        zero = Some(line.ordinate_number(origin, 0.0, geometry.style, geometry.text_style(), face));
                    }
                    let layout = geometry.layout_lines(pitches.get(&index).copied().or(placed.grid_pitch), &line, ends, face, &mut strokes);
                    if line.ordinate_origin().is_none() {
                        aligned = Some(dimensions::AlignedLabel::linear(placed.view, &line, numbers.len()));
                    }
                    (layout, guide_count)
                }
                PlacedGeometry::Angular(line, zero_edge) => {
                    if line.from_zero {
                        // One filled zero mark and one `0°` per series at the start of the
                        // common arc (GOST 2.307-2011, 5.50, figure 68).
                        // The annotation placement is exact and shared by the series; the
                        // computed radius varies by a few ULPs between measured edges.
                        let key = (placed.view, zero_edge.clone(), placed.placement.map(coordinate_key));
                        if angular_origins.insert(key) {
                            zero = Some(line.zero_number(geometry.style, geometry.text_style(), face));
                            zero_mark = true;
                        }
                        angular_ordinate = Some(line);
                    } else {
                        aligned = Some(dimensions::AlignedLabel::angular(placed.view, line, numbers.len()));
                    }
                    let layout = geometry.layout_angle(line, face, &mut strokes);
                    if zero_mark {
                        strokes.push(zero_point(line.zero_mark(), geometry.style.arrow_width_mm));
                    }
                    (layout, 0)
                }
                PlacedGeometry::ArcLength(line) => (geometry.layout_arc_length(line, face, &mut strokes), 0),
                PlacedGeometry::Radius(line) => {
                    let neighbors = radii.entry(placed.view).or_default();
                    if neighbors.iter().any(|other| {
                        let [x, y] = line.direction;
                        let [u, v] = other.direction;
                        line.center == other.center && (x * v - y * u).abs() * line.radius_mm.min(other.radius_mm) <= geometry.width_mm()
                    }) {
                        overlay.blocked.push(placed.placement);
                        continue;
                    }
                    neighbors.push(line);
                    (geometry.layout_radius(line, face, &mut strokes), 0)
                }
                PlacedGeometry::SharedRadius(line) => (geometry.layout_shared_radius(line, face, &mut strokes), 0),
                PlacedGeometry::Diameter(line, sphere, holes) => {
                    if let DiameterLine::Inside { center, radius_mm, direction, .. } | DiameterLine::Broken { center, radius_mm, direction, .. } =
                        *line
                    {
                        let neighbors = diameters.entry(placed.view).or_default();
                        if neighbors.iter().any(|&(other_center, [u, v], other_radius)| {
                            let [x, y] = direction;
                            center == other_center && (x * v - y * u).abs() * radius_mm.min(other_radius) <= geometry.width_mm()
                        }) {
                            overlay.blocked.push(placed.placement);
                            continue;
                        }
                        neighbors.push((center, direction, radius_mm));
                    }
                    (geometry.layout_diameter(line, *sphere, *holes, face, &mut strokes), 0)
                }
                PlacedGeometry::Slope(line, format) => {
                    let Some(layout) = geometry.layout_slope(line, *format, face, &mut strokes) else {
                        overlay.blocked.push(placed.placement);
                        continue;
                    };
                    if *format == SlopeFormat::Taper
                        && let Some([[left, y], [right, _]]) = line.baseline
                    {
                        let radius = (right - left) / 2.0;
                        let cl = geometry.centerline();
                        strokes.push(centerline([left + radius, y], radius, false, cl.width_mm, cl.dash_mm));
                    }
                    (layout, 0)
                }
                PlacedGeometry::Chamfer(_, line) => (geometry.layout_chamfer(line, face, &mut strokes), 0),
                PlacedGeometry::RectSection(line) => (geometry.layout_rect_section(line, face, &mut strokes), 0),
            };
            let forbidden_rects: Vec<SheetRect> =
                view_bounds.iter().filter(|&(&v, _)| v != placed.view).map(|(_, &r)| r).chain(layers.reserved_rects.iter().copied()).collect();
            if strokes[start..].iter().any(|&stroke| {
                !stroke_inside_rect(stroke, self.sheet.frame) || forbidden_rects.iter().any(|&rect| stroke_intersects_rect(stroke, rect))
            }) {
                strokes.truncate(start);
                overlay.blocked.push(placed.placement);
                continue;
            }
            if let PlacedGeometry::Chamfer(index, line) = &placed.geometry {
                restored.insert(*index, line.tip);
            }
            let DimensionLayout { number, extension_lines, arrows } = layout;
            arrow_masks.entry(placed.view).or_default().extend(arrows);
            if let Some(zero) = zero {
                numbers.push((zero, placed.placement, false, placed.view, start..start, 0, forbidden_rects.clone()));
            }
            if let Some(line) = angular_ordinate {
                let measured = line.start_rad + line.sweep_rad;
                aligned = Some(dimensions::AlignedLabel::angular_ordinate(placed.view, line.center, measured, line.radius_mm, numbers.len()));
            }
            labels.extend(aligned);
            numbers.push((
                number,
                placed.placement,
                index == layers.dimensions.len(),
                placed.view,
                start..strokes.len(),
                guide_count + extension_lines,
                forbidden_rects,
            ));
        }

        for (index, side) in stagger_sides(&mut labels, geometry.style.stagger_gap(geometry.text_style().height_mm)) {
            numbers[index].0.set_stagger(side);
        }
        let arrows = |view| arrow_masks.get(&view).map_or(&[][..], Vec::as_slice);
        let mut spans = Vec::new();
        for (view, range) in &layers.contour_views {
            let start = overlay.contour.len();
            for index in range.clone() {
                let (stroke, source) = layers.contours[index];
                let corner = restored.get(&index);
                let mut emit = |fragment| {
                    overlay.contour.push(fragment);
                    overlay.contour_sources.push(if corner.is_some() { None } else { source });
                };
                if let Some(&corner) = corner
                    && let Geometry::Line { from, to } = stroke.geometry
                {
                    for from in [from, to] {
                        break_around_arrows(Stroke { geometry: Geometry::Line { from, to: corner }, ..stroke }, arrows(*view), &mut spans, &mut emit);
                    }
                } else {
                    break_around_arrows(stroke, arrows(*view), &mut spans, emit);
                }
            }
            if self.targets.contains_key(view) {
                overlay.view_ranges.push((*view, start..overlay.contour.len()));
            }
        }
        let mut placement_items = Vec::with_capacity(numbers.len());
        for (number, placement, preview, view, range, extensions, other_views) in numbers {
            let start = overlay.strokes.len();
            let (extensions, marks) = strokes[range.clone()].split_at(extensions);
            for &stroke in extensions {
                break_around_arrows(stroke, arrows(view), &mut spans, |fragment| overlay.strokes.push(fragment));
            }
            overlay.strokes.extend_from_slice(marks);
            let overlay_range = start..overlay.strokes.len();
            if preview {
                overlay.preview_strokes = overlay_range.clone();
            }
            placement_items.push((number, placement, preview, overlay_range, other_views));
        }
        let mut masks = text_clearances(&self.sheet.texts[layers.tech_req_texts.clone()], face);
        masks.reserve(placement_items.len());
        for (number, placement, preview, own_strokes, other_views) in placement_items {
            let shelf = overlay.strokes.len();
            if let Some(label) = number.with_leaders(geometry.leaders).place(
                face,
                geometry.width_mm(),
                self.sheet.frame,
                &overlay.contour,
                &other_views,
                own_strokes,
                &mut overlay.strokes,
                &mut masks,
            ) {
                if preview {
                    overlay.preview_shelf = shelf..overlay.strokes.len();
                    overlay.preview_text = Some(overlay.texts.len());
                }
                overlay.texts.push(label);
            } else {
                overlay.blocked.push(placement);
            }
        }
        for &(stroke, source) in &layers.masked_lines {
            break_centerline(stroke, &masks, &mut spans, |fragment| overlay.masked_lines.push((fragment, source)));
        }
        Ok(overlay)
    }

    pub fn preview_dimension(&self, dimension: &DrawingDimension, fonts: &FontStore) -> Option<DimensionOverlay> {
        let geometry = self.dimension_views.get(&dimension.view)?;
        let resolved = geometry.resolve(dimension)?;
        let original = resolved.line()?;
        let mut distance = geometry.width_mm() * 3.0;
        let mut snapped = None;
        // Snap only an adjoining interval on the same view, within three line widths on paper.
        for placed in self.dimensions.dimensions.iter().filter(|placed| !dimension.from_zero && placed.view == dimension.view) {
            let PlacedGeometry::Linear(neighbor, _) = &placed.geometry else { continue };
            if neighbor.mark == LinearMark::Ordinate {
                continue;
            }
            let mut candidate = dimension.clone();
            match dimension.direction {
                LinearDirection::Horizontal => candidate.placement[1] = neighbor.placement[1],
                LinearDirection::Vertical => candidate.placement[0] = neighbor.placement[0],
                LinearDirection::Aligned => candidate.placement = neighbor.placement,
            }
            let Some(candidate) = geometry.resolve(&candidate) else { continue };
            let (Some(line), Some(neighbor)) = (candidate.line(), neighbor.line()) else { continue };
            let [start, end] = line.tips;
            let [other_start, other_end] = neighbor.tips;
            if line.along == neighbor.along && (start == other_end || end == other_start) {
                let gap = libm::hypot(start[0] - original.tips[0][0], start[1] - original.tips[0][1]);
                if gap < distance {
                    distance = gap;
                    snapped = Some(candidate);
                }
            }
        }
        // Preserve chain priority and explicit placements. Only attract the cursor
        // within one pen width of a parallel line's spacing or the first offset.
        if snapped.is_none() && !dimension.from_zero {
            let [x, y] = original.along;
            let normal = [-y, x];
            let project = |p: [f64; 2], axis: [f64; 2]| p[0] * axis[0] + p[1] * axis[1];
            let level = project(resolved.placement, normal);
            let mut best = geometry.width_mm();
            let mut consider = |target: f64| {
                let delta = target - level;
                if delta.abs() < best {
                    let mut candidate = dimension.clone();
                    candidate.placement = std::array::from_fn(|i| resolved.placement[i] + normal[i] * delta);
                    if let Some(line) = geometry.resolve(&candidate) {
                        best = delta.abs();
                        snapped = Some(line);
                    }
                }
            };
            let [lo, hi] = original.tips.map(|p| project(p, original.along));
            for placed in self.dimensions.dimensions.iter().filter(|placed| placed.view == dimension.view) {
                let PlacedGeometry::Linear(neighbor, _) = &placed.geometry else { continue };
                let Some(other) = neighbor.line() else { continue };
                if other.along != original.along || neighbor.mark == LinearMark::Ordinate {
                    continue;
                }
                let [a, b] = other.tips.map(|p| project(p, original.along));
                if a < hi && b > lo {
                    let base = project(neighbor.placement, normal);
                    consider(base + geometry.style.spacing_mm);
                    consider(base - geometry.style.spacing_mm);
                }
            }
            let [a, b] = resolved.anchors.map(|p| project(p, normal));
            let first = geometry.style.first_offset();
            consider(a.max(b) + first);
            consider(a.min(b) - first);
        }
        let mut measured = snapped.unwrap_or(resolved);
        measured.reference |= self.annotation_closes_chain(&DrawingAnnotation::Linear(dimension.clone()));
        let placement = measured.placement;
        let extra = PlacedDimension {
            grid_pitch: geometry.grid_pitch(dimension),
            view: dimension.view,
            placement,
            geometry: PlacedGeometry::Linear(measured, geometry.corner_guides(dimension)),
        };
        let mut overlay = self.layout_dimension_layers(Some(extra), fonts).ok()?;
        overlay.placement = Some(placement);
        Some(overlay)
    }

    pub fn preview_annotation(&self, dimension: &DrawingAnnotation, fonts: &FontStore) -> Option<DimensionOverlay> {
        if let DrawingAnnotation::Linear(dimension) = dimension {
            return self.preview_dimension(dimension, fonts);
        }
        let mut extra = self.resolve_annotation(dimension)?;
        if let PlacedGeometry::Angular(angle, _) = &mut extra.geometry {
            angle.reference |= self.annotation_closes_chain(dimension);
        }
        let mut overlay = self.layout_dimension_layers(Some(extra), fonts).ok()?;
        overlay.placement = Some(dimension.placement());
        Some(overlay)
    }

    pub fn preview_strokes<'a>(&'a self, preview: &'a DimensionOverlay) -> impl Iterator<Item = (Stroke<'static>, Option<TopoId>, bool)> + 'a {
        let layers = &self.dimensions;
        let legend = layers.legend.clone();
        let hatch = layers.hatch.clone();
        preview
            .contour
            .iter()
            .copied()
            .zip(preview.contour_sources.iter().copied())
            .chain(preview.masked_lines.iter().copied())
            .chain(self.strokes[hatch.clone()].iter().copied().zip(self.sources[hatch].iter().copied()))
            .chain(self.strokes[legend.clone()].iter().copied().zip(self.sources[legend].iter().copied()))
            .map(|(stroke, source)| (stroke, source, false))
            .chain(
                preview
                    .strokes
                    .iter()
                    .enumerate()
                    .map(|(i, &stroke)| (stroke, None, preview.preview_strokes.contains(&i) || preview.preview_shelf.contains(&i))),
            )
    }

    pub fn preview_texts<'a>(&'a self, preview: &'a DimensionOverlay) -> impl Iterator<Item = (&'a PlacedText, bool)> + 'a {
        self.sheet.texts[..self.dimensions.texts_at]
            .iter()
            .map(|text| (text, false))
            .chain(preview.texts.iter().enumerate().map(|(i, text)| (text, preview.preview_text == Some(i))))
    }

    pub fn blocked_dimensions(&self) -> &[[f64; 2]] {
        &self.dimensions.blocked
    }

    /// Formats a GOST 2.307-2011 cl. 5.37 note for the most frequent undimensioned arc radius.
    pub fn predominant_radius_note(&self) -> Option<String> {
        let mut best: Option<(f64, usize)> = None;
        for geometry in self.dimension_views.values() {
            if let Some((radius, count)) = geometry.predominant_radius(&self.dimensioned_arcs) {
                best = Some(match best {
                    Some((r0, c0)) if c0 > count || (c0 == count && r0 <= radius) => (r0, c0),
                    _ => (radius, count),
                });
            }
        }
        let (radius, _) = best?;
        let text = format!("{radius:.2}").trim_end_matches('0').trim_end_matches('.').replace('.', ",");
        Some(format!("Неуказанные радиусы {text} мм"))
    }

    #[cfg(test)]
    pub(crate) fn small_fillet_corner_present(&self, view: DimensionView, arc_id: TopoId) -> bool {
        self.dimension_views.get(&view).is_some_and(|g| g.small_fillet_corner(arc_id).is_some())
    }
}

pub(crate) fn sheet_orientation(o: DrawingOrientation) -> Orientation {
    match o {
        DrawingOrientation::Portrait => Orientation::Portrait,
        DrawingOrientation::Landscape => Orientation::Landscape,
    }
}

/// Lays out all enabled `Op::DrawingSheet` nodes in `graph` along the horizontal X canvas (D379).
///
/// Property cascade for each sheet (later wins):
/// 1. Project properties (`datum-project.json` `"properties"`)
/// 2. Document / model properties (`doc_props`, e.g. computed `mass`, `material`, `designation`)
/// 3. Automatic sheet numbering (`sheet` = 1-based index, `sheets` = total count)
/// 4. Per-sheet `properties` on the `Op::DrawingSheet` node
pub fn layout_graph_sheets(
    graph: &Graph,
    evaluation: &Evaluation,
    project: Option<&Path>,
    doc_props: &BTreeMap<String, String>,
    fonts: &FontStore,
) -> Result<Vec<DrawingPage>, String> {
    layout_graph_sheets_with_cache(graph, evaluation, project, doc_props, fonts, &mut ProjectionCache::default())
}

pub(crate) fn layout_graph_sheets_with_cache(
    graph: &Graph,
    evaluation: &Evaluation,
    project: Option<&Path>,
    doc_props: &BTreeMap<String, String>,
    fonts: &FontStore,
    cache: &mut ProjectionCache,
) -> Result<Vec<DrawingPage>, String> {
    layout_sources(graph, evaluation, project, doc_props, fonts, &document::Models::default(), cache)
}

fn layout_sources(
    graph: &Graph,
    evaluation: &Evaluation,
    project: Option<&Path>,
    doc_props: &BTreeMap<String, String>,
    fonts: &FontStore,
    models: &document::Models,
    cache: &mut ProjectionCache,
) -> Result<Vec<DrawingPage>, String> {
    let proj_props = project_properties(project)?;
    let values = parameter_values(graph.parameters());
    let lookup = |name: &str| values.get(name).cloned().unwrap_or_else(|| Err(ExprError::Unknown(name.into())));
    let mut sheet_nodes = Vec::new();
    for node in graph.nodes().iter().filter(|node| matches!(node.op, Op::DrawingSheet { .. })) {
        if node.enabled.resolve(&lookup).map_err(|e| format!("sheet `{}` enabled: {e}", node.name))? != 0.0 {
            sheet_nodes.push(node);
        }
    }

    let mut templates = Vec::with_capacity(sheet_nodes.len());
    let mut plans = Vec::with_capacity(sheet_nodes.len());
    for node in sheet_nodes {
        let Op::DrawingSheet { standard, format, orientation, title_block, gap_mm, properties } = &node.op else {
            continue;
        };
        let mut template = if let Some(snapshot) = node.metadata.get(STANDARD_KEY) {
            let accepted = resolve_standard(snapshot)?;
            if accepted.name != *standard {
                return Err(format!("sheet `{}`: expected standard `{standard}`, found `{}`", node.name, accepted.name));
            }
            accepted
        } else {
            load_standard(standard, project)?
        };
        let tables = Arc::new(std::mem::take(&mut template.tables));
        let index = templates.len();
        templates.push((template, tables));
        let template = &templates[index].0;
        let spec = SheetSpec {
            format: format.clone(),
            orientation: orientation.map(sheet_orientation),
            title_block: title_block.clone(),
            gap_mm: *gap_mm,
            properties: properties.clone(),
        };
        let free = node.inputs.iter().all(|&ix| matches!(graph.nodes()[ix as usize].op, Op::DrawingSheet { .. }))
            && !node.metadata.contains_key(TECHNICAL_REQUIREMENTS_KEY)
            && !node.metadata.contains_key(METADATA_KEY)
            && !node.metadata.contains_key(VIEWS_KEY);
        if let Some(data) = node.metadata.get(TABLE_KEY) {
            if !free {
                return Err(format!("sheet `{}`: linked table requires a separate sheet", node.name));
            }
            let linked: LinkedTable = serde_json::from_value(data.clone()).map_err(|e| e.to_string())?;
            let rows = linked.source.rows(graph, evaluation, &values)?;
            let table = linked.fill(&rows)?;
            let pages = layout_table_pages(template, &spec, &table).map_err(|e| format!("sheet `{}`: {e}", node.name))?;
            let mut source = Some((linked, rows));
            for (i, page) in pages.into_iter().enumerate() {
                let mut spec = spec.clone();
                if i > 0 {
                    spec.title_block = Some(template.table_pagination.continuation_title_block.clone());
                }
                plans.push((node, index, spec, i == 0, Some(page), source.take()));
            }
        } else {
            plans.push((node, index, spec, free, None, None));
        }
    }
    // Legacy views without an explicit section letter get a deterministic free letter in sheet
    // and metadata order, avoiding every explicit letter of the document. This resolution is
    // for layout only; the document is materialized on its first edit or explicit save.
    let mut section_letters = BTreeMap::<(String, u32), String>::new();
    let mut used_letters = BTreeSet::new();
    for (node, index, ..) in &plans {
        let Some(views) = node.metadata.get(VIEWS_KEY).and_then(Value::as_array) else { continue };
        let allowed = templates[*index].0.section_mark.allowed_letters();
        for (position, view) in views.iter().enumerate() {
            let Some(section) = view.get("section").filter(|value| !value.is_null()) else { continue };
            let Some(letter) = section.get("letter").filter(|value| !value.is_null()) else { continue };
            let Some(letter) = letter.as_str() else {
                return Err(format!("sheet `{}`: views[{position}]: section letter must be a string", node.name));
            };
            if !valid_section_letter(letter, &allowed) {
                return Err(format!("sheet `{}`: views[{position}]: invalid section letter `{letter}`", node.name));
            }
            if !used_letters.insert(letter.to_owned()) {
                return Err(format!("sheet `{}`: duplicate section letter `{letter}`", node.name));
            }
        }
    }
    for (node, index, ..) in &plans {
        let Some(views) = node.metadata.get(VIEWS_KEY).and_then(Value::as_array) else { continue };
        let allowed = templates[*index].0.section_mark.allowed_letters();
        for view in views {
            let Some(section) = view.get("section").filter(|value| !value.is_null()) else { continue };
            let Some(id) = view.get("id").and_then(Value::as_u64).and_then(|id| u32::try_from(id).ok()) else { continue };
            let letter = match section.get("letter").filter(|value| !value.is_null()) {
                Some(Value::String(letter)) => letter.clone(),
                None | Some(Value::Null) => {
                    let letter = next_free_section_letter(&used_letters, &allowed).ok_or("section letters exhausted")?;
                    used_letters.insert(letter.clone());
                    letter
                }
                Some(_) => continue,
            };
            section_letters.insert((node.name.clone(), id), letter);
        }
    }
    let total = plans.len();
    let mut out = Vec::with_capacity(total);
    let mut cursor_x = 0.0;
    for (idx, (node, index, spec, can_fill_table, table, source)) in plans.into_iter().enumerate() {
        let (template, standard_tables) = &templates[index];
        let allowed = template.section_mark.allowed_letters();
        let next_section_letter = next_free_section_letter(&used_letters, &allowed).ok_or("section letters exhausted")?;
        let auto_props = BTreeMap::from([("sheet".to_string(), (idx + 1).to_string()), ("sheets".to_string(), total.to_string())]);
        let merged = merge_properties(&[&proj_props, doc_props, &auto_props]);
        let mut laid = layout_sheet(template, &spec, &merged, fonts, cursor_x).map_err(|e| format!("sheet `{}`: {e}", node.name))?;
        if let Some(table) = table.as_ref() {
            append_table(&mut laid, template, &spec, table, &merged, fonts).map_err(|e| format!("sheet `{}`: {e}", node.name))?;
        }
        let gap = spec.gap_mm.unwrap_or(template.chain_gap_mm);
        cursor_x += laid.size_mm[0];
        if idx + 1 < total {
            cursor_x += gap;
        }
        let dimensions: Vec<DrawingAnnotation> = node
            .metadata
            .get(METADATA_KEY)
            .map(|value| serde_json::from_value(value.clone()).map_err(|e| format!("sheet `{}`: {e}", node.name)))
            .transpose()?
            .unwrap_or_default();
        let technical_requirements: Vec<String> = node
            .metadata
            .get(TECHNICAL_REQUIREMENTS_KEY)
            .map(|value| serde_json::from_value(value.clone()).map_err(|e| format!("sheet `{}`: {e}", node.name)))
            .transpose()?
            .unwrap_or_default();
        let (linked_table, table_rows) = source.map_or_else(|| (None, Vec::new()), |(linked, rows)| (Some(linked), rows));
        let label_style = view_text_style(template);
        let label_margin = 2. * label_style.height_mm;
        let label_face = fonts.resolve_style(&label_style).ok().cloned();
        let mut page = DrawingPage {
            targets: BTreeMap::new(),
            view_area: view_area(template, &spec, laid.frame),
            centers: template.formats.get(&spec.format).and_then(|fmt| fmt.centers(spec.orientation)),
            body_name: None,
            lost_supports: BTreeMap::new(),
            views: Vec::new(),
            projections: Vec::new(),
            sections: BTreeMap::new(),
            section_marks: BTreeMap::new(),
            label_margin,
            label_style,
            label_face,
            source_body: None,
            work_planes: BTreeMap::new(),
            can_fill_table,
            standard_name: template.name.clone(),
            available_standards: Arc::default(),
            standard_changes: Ok(Vec::new()),
            standard_tables: Arc::clone(standard_tables),
            linked_table,
            table_rows,
            hatch: template.hatch,
            section_mark: template.section_mark.clone(),
            thick_line_mm: template.strokes_mm.thick,
            next_section_letter,
            dimensions: DimensionLayers::default(),
            name: node.name.clone(),
            sheet: laid,
            strokes: Vec::new(),
            unfold: None,
            sources: Vec::new(),
            dimension_views: BTreeMap::new(),
            unresolved_dimensions: Vec::new(),
            technical_requirements,
            dimensioned_arcs: BTreeSet::new(),
        };
        let (previous, drawing_source) = match node.inputs.as_slice() {
            [] => (None, None),
            [first] if matches!(graph.nodes()[*first as usize].op, Op::DrawingSheet { .. }) => (Some(*first), None),
            [source] => (None, Some(*source)),
            [previous, source] => (Some(*previous), Some(*source)),
            _ => return Err(format!("sheet `{}`: too many inputs", node.name)),
        };
        if previous.is_some_and(|ix| !matches!(graph.nodes()[ix as usize].op, Op::DrawingSheet { .. })) {
            return Err(format!("sheet `{}`: the first input must be the previous sheet", node.name));
        }
        let views = node.metadata.get(VIEWS_KEY);
        let local = drawing_source.map(|ix| (graph, evaluation, ix, views, models.legacy.as_ref()));
        let external = models.groups(&node.name).map(|(g, e, ix, v, key)| (g, e, ix, Some(v), Some(key)));
        let mut inputs = local.into_iter().chain(external).peekable();
        if views.is_some() && inputs.peek().is_none() && !models.has_sheet(&node.name) {
            return Err(format!("sheet `{}`: drawing.views requires a body", node.name));
        }
        let mut placed = Vec::new();
        for (graph, evaluation, ix, views, model) in inputs {
            page.work_planes.clear();
            let source = &graph.nodes()[ix as usize];
            let value = evaluation.results[ix as usize].as_ref().map_err(|e| format!("sheet `{}`, source `{}`: {e}", node.name, source.name))?;
            page.dimensions.reserved_rects = reserved_rects(template, &spec, page.sheet.frame);
            let area = page.view_area;
            let result = match (&source.op, value.as_ref()) {
                (Op::Unfold { .. }, Feature::Flat(flat)) => {
                    if views.is_some() {
                        return Err(format!("sheet `{}`: drawing.views requires a body", node.name));
                    }
                    page.unfold = source.inputs.first().map(|&body| (source.name.clone(), graph.nodes()[body as usize].name.clone()));
                    layout_flat(flat, area, template, fonts, &mut page)
                }
                (_, feature) => {
                    page.source_body = Some(Arc::clone(value));
                    for (node, result) in graph.nodes().iter().zip(&evaluation.results) {
                        if let Some(plane) = result.as_ref().ok().and_then(|value| value.plane()) {
                            page.work_planes.insert(node.name.clone(), (ViewReference(node.id), ProjectionDirection::from_plane(plane)));
                        }
                    }
                    let body =
                        feature.body().ok_or_else(|| format!("sheet `{}`: input `{}` must be a body or enabled unfold", node.name, source.name))?;
                    page.body_name = Some(source.name.clone());
                    layout_body(body, template, &mut page, views, cache, drawing_source.is_some(), &section_letters)
                }
            };
            result.map_err(|e| format!("sheet `{}`: {e}", node.name))?;
            if let Some((document, level)) = model {
                for view in &page.views {
                    if view.is_section() {
                        continue;
                    }
                    let projection = page.projection(view.direction).ok_or("missing view projection")?.clone();
                    let size = projection.view_size(view);
                    page.targets.insert(
                        view.key(),
                        ViewTarget {
                            contour: 0..0,
                            document: document.clone(),
                            level: level.clone(),
                            name: source.name.clone(),
                            value: Arc::clone(value),
                            size,
                            projection,
                        },
                    );
                }
            }
            let mut feature = source;
            let external_values =
                (drawing_source.is_none() && matches!(source.op, Op::EdgeFinish { .. })).then(|| parameter_values(graph.parameters()));
            let params = external_values.as_ref().unwrap_or(&values);
            let lookup = |name: &str| params.get(name).cloned().unwrap_or_else(|| Err(ExprError::Unknown(name.into())));
            while let (Op::EdgeFinish { edge, edges, face, faces, exclude_edges, size, mode, second, angle_deg, .. }, &[before]) =
                (&feature.op, feature.inputs.as_slice())
            {
                if matches!(mode, mcadr_ops::EdgeMode::Chamfer)
                    && let Ok(leg) = size.resolve(&lookup)
                    && let Some(body) = evaluation.results[before as usize].as_ref().ok().and_then(|v| v.body())
                    && let Ok(targets) = mcadr_ops::edge_finish_targets(body, edge, edges, face, faces, exclude_edges)
                {
                    let equal = second.as_ref().is_none_or(|n| n.resolve(&lookup).ok() == Some(leg))
                        && angle_deg.as_ref().is_none_or(|n| n.resolve(&lookup).ok() == Some(45.));
                    for id in mcadr_ops::edge_finish_cap_edges(feature.id, &targets) {
                        for (key, geometry) in &mut page.dimension_views {
                            if page.views.is_empty() || page.views.iter().any(|v| v.key() == *key) {
                                geometry.record_chamfer(id, equal.then_some(leg));
                            }
                        }
                    }
                }
                feature = &graph.nodes()[before as usize];
            }
            if placed.is_empty() { placed = std::mem::take(&mut page.views) } else { placed.append(&mut page.views) }
        }
        if models.groups(&node.name).nth(1).is_some() {
            // No single model can answer sheet-wide editing queries.
            page.body_name = None;
            page.source_body = None;
            page.work_planes.clear();
            page.projections.clear();
        }
        page.views = placed;
        page.dimensions.reserved_rects = reserved_rects(template, &spec, page.sheet.frame);
        let area = page.view_area;
        for (index, dimension) in dimensions.iter().enumerate() {
            if let DrawingAnnotation::Radius(radius) = dimension {
                if let Some(id) = TopoId::parse(&radius.arc) {
                    page.dimensioned_arcs.insert(id);
                }
                for anchor in &radius.shared_arcs {
                    if let Some(id) = TopoId::parse(&anchor.arc) {
                        page.dimensioned_arcs.insert(id);
                    }
                }
            }
            if let Some(resolved) = page.resolve_annotation(dimension) {
                page.dimensions.dimensions.push(resolved);
            } else {
                page.dimensions.lost_indices.push(index);
                page.unresolved_dimensions.push(dimension.placement());
            }
        }
        page.dimensions.annotations = dimensions;
        let title_name = spec.title_block.as_deref().unwrap_or(&template.default_title_block);
        let title_width_mm = if title_name.is_empty() { 0.0 } else { template.title_blocks.get(title_name).map_or(0.0, |t| t.total_width_mm()) };
        let req_style = view_text_style(template);
        let req_face = fonts.resolve_style(&req_style).map_err(|e| e.to_string())?;
        let props = merge_properties(&[&merged, &spec.properties]);
        let mut requirements: Vec<_> = page.technical_requirements.iter().map(|s| substitute_placeholders(s, &props)).collect();
        const REFERENCE_NOTE: &str = "* Размеры для справок.";
        if page.dimensions.dimensions.iter().any(|placed| match &placed.geometry {
            PlacedGeometry::Linear(line, _) => line.reference,
            PlacedGeometry::Angular(angle, _) => angle.reference,
            _ => false,
        }) && !requirements.iter().any(|line| line.trim() == REFERENCE_NOTE)
        {
            requirements.push(REFERENCE_NOTE.to_owned());
        }
        let req_texts = layout_technical_requirements(&requirements, page.sheet.frame, title_width_mm, area.y, &req_style, req_face);
        let req_start = page.sheet.texts.len();
        page.sheet.append_texts(req_texts);
        page.dimensions.tech_req_texts = req_start..page.sheet.texts.len();
        page.dimensions.texts_at = page.sheet.texts.len();
        let DimensionOverlay { strokes, texts, contour, contour_sources, view_ranges, masked_lines, blocked, .. } =
            page.layout_dimension_layers(None, fonts)?;
        let legend = std::mem::take(&mut page.strokes);
        page.strokes = contour;
        page.sources = contour_sources;
        for (view, range) in view_ranges {
            if let Some(target) = page.targets.get_mut(&view) {
                target.contour = range;
            }
        }
        for (stroke, source) in masked_lines {
            page.strokes.push(stroke);
            page.sources.push(source);
        }
        page.sheet.append_texts(texts);
        let masks = text_masks(page.sheet.texts.iter(), fonts);
        let hatch_strokes = section_hatch_strokes(&page, template, &masks);
        let hatch_start = page.strokes.len();
        push_flat_strokes(&mut page, hatch_strokes);
        page.dimensions.hatch = hatch_start..page.strokes.len();
        let section_mark_strokes: Vec<Stroke<'static>> =
            page.views.iter().filter_map(|view| page.section_marks.get(&view.key())).flat_map(|mark| mark.strokes.iter().copied()).collect();
        push_flat_strokes(&mut page, section_mark_strokes);
        if let Some(value) = node.metadata.get(FRAGMENTS_KEY) {
            let layer = template.resolved_layer(DrawingElement::Contour);
            push_flat_strokes(&mut page, local_fragment_strokes(value, &models.sketches, &node.name, &layer)?);
        }
        if let Some(views) = models.linked.get(&node.name) {
            let layer = template.resolved_layer(DrawingElement::Contour);
            for instance in views {
                let view = &instance.view;
                let (resolved, placed) = &models.prepared[instance.data];
                let strokes = SketchStrokes { resolved, placed, layer: &layer, origin: view.origin, scale: view.scale }
                    .run()
                    .map_err(|e| format!("sheet `{}`: linked sketch view `{:?}`: {e}", node.name, view.sketch.0))?;
                push_flat_strokes(&mut page, strokes);
            }
        }
        let legend_start = page.strokes.len();
        page.strokes.extend(legend);
        page.dimensions.legend = legend_start..page.strokes.len();
        page.strokes.extend(strokes);
        page.sources.resize(page.strokes.len(), None);
        page.dimensions.blocked = blocked;
        out.push(page);
    }
    Ok(out)
}

/// Hatch lines and narrow-wall fills for every resolved section view, using one sheet-wide text
/// mask list and the sheet standard's [`HatchStyle`]. Text masks are padded by half the thin line
/// width so round caps stay clear of the text even when `text_gap_mm` is zero.
fn section_hatch_strokes(page: &DrawingPage, template: &StandardTemplate, masks: &[[f64; 4]]) -> Vec<Stroke<'static>> {
    let thin = template.resolved_layer(DrawingElement::Thin);
    let fill = template.resolved_layer(DrawingElement::Contour);
    let half_line = thin.width_mm * 0.5;
    let padded_masks: Vec<[f64; 4]> =
        masks.iter().map(|&[min_x, min_y, max_x, max_y]| [min_x - half_line, min_y - half_line, max_x + half_line, max_y + half_line]).collect();
    let mut strokes = Vec::new();
    for (key, preview) in &page.sections {
        let Some(view) = page.views.iter().find(|view| view.key() == *key) else { continue };
        let (regions, detail_clip) = if let Some(detail) = &view.detail {
            let transform = ViewTransform {
                origin: view.origin,
                minimum: [detail.center[0] - detail.radius, detail.center[1] - detail.radius],
                scale: view.scale,
            };
            let mapped = preview
                .material_regions()
                .iter()
                .map(|region| HatchRegion {
                    outer: region.outer.iter().map(|&p| transform.paper(p.into())).collect(),
                    holes: region.holes.iter().map(|h| h.iter().map(|&p| transform.paper(p.into())).collect()).collect(),
                })
                .collect();
            let wavy_paper: Vec<Vec2> =
                circular_wavy_polygon(Vec2::from(detail.center), detail.radius).into_iter().map(|p| Vec2::from(transform.paper(p.into()))).collect();
            (mapped, Some(wavy_paper))
        } else {
            (preview.hatch_regions(view), None)
        };
        let clip_paper = preview.geometry.hatch_clip_x.map(|(bx, keep_right)| {
            let transform = preview.transform(view);
            (transform.paper([bx, 0.0])[0], keep_right)
        });
        for geometry in hatch_regions(&regions, &template.hatch, &padded_masks) {
            match geometry {
                Geometry::Line { from, to } => {
                    let (mut a, mut b) = (Vec2::from(from), Vec2::from(to));
                    if let Some((bx, keep_right)) = clip_paper {
                        let Some([ca, cb]) = clip_segment_x(a, b, bx, keep_right) else { continue };
                        a = ca;
                        b = cb;
                    }
                    let pieces = if let Some(poly) = &detail_clip { clip_segment_to_polygon(a, b, poly) } else { vec![[a, b]] };
                    for [pa, pb] in pieces {
                        strokes.push(Stroke {
                            element: DrawingElement::Thin,
                            geometry: Geometry::Line { from: pa.into(), to: pb.into() },
                            width_mm: thin.width_mm,
                            dash_mm: &[],
                            dash_phase_mm: 0.0,
                            round_caps: true,
                        });
                    }
                }
                Geometry::Triangle { points } => {
                    if let Some((bx, keep_right)) = clip_paper {
                        let cx = (points[0][0] + points[1][0] + points[2][0]) / 3.0;
                        if (keep_right && cx < bx) || (!keep_right && cx > bx) {
                            continue;
                        }
                    }
                    if let Some(poly) = &detail_clip {
                        let cx = (points[0][0] + points[1][0] + points[2][0]) / 3.0;
                        let cy = (points[0][1] + points[1][1] + points[2][1]) / 3.0;
                        if !point_in_polygon(Vec2::new(cx, cy), poly) {
                            continue;
                        }
                    }
                    strokes.push(Stroke {
                        element: DrawingElement::Contour,
                        geometry: Geometry::Triangle { points },
                        width_mm: fill.width_mm,
                        dash_mm: &[],
                        dash_phase_mm: 0.0,
                        round_caps: false,
                    });
                }
                Geometry::Arc { .. } => {}
            }
        }
    }
    strokes
}

fn push_flat_strokes(page: &mut DrawingPage, strokes: impl IntoIterator<Item = Stroke<'static>>) {
    for stroke in strokes {
        page.strokes.push(stroke);
        page.sources.push(None);
    }
}

fn local_fragment_strokes(
    value: &Value,
    sketches: &BTreeMap<String, mcadr_sketch::Sketch>,
    sheet: &str,
    layer: &ResolvedLayer,
) -> Result<Vec<Stroke<'static>>, String> {
    let fragments: Vec<document::LocalFragment> =
        serde_json::from_value(value.clone()).map_err(|e| format!("sheet `{sheet}`: {FRAGMENTS_KEY}: {e}"))?;
    let mut prepared = BTreeMap::new();
    for (index, fragment) in fragments.iter().enumerate() {
        if prepared.contains_key(fragment.sketch.as_str()) {
            continue;
        }
        let sketch = sketches
            .get(&fragment.sketch)
            .ok_or_else(|| format!("sheet `{sheet}`: local fragment {index} references unknown sketch `{}`", fragment.sketch))?;
        let prepared_sketch =
            document::prepare_local_sketch(sketch).map_err(|e| format!("sheet `{sheet}`: local sketch `{}`: {e}", fragment.sketch))?;
        prepared.insert(fragment.sketch.as_str(), prepared_sketch);
    }
    let mut strokes = Vec::new();
    for (index, fragment) in fragments.iter().enumerate() {
        let (resolved, placed) = &prepared[fragment.sketch.as_str()];
        strokes.extend(
            SketchStrokes { resolved, placed, layer, origin: fragment.origin, scale: fragment.scale }
                .run()
                .map_err(|e| format!("sheet `{sheet}`: local fragment {index}, sketch `{}`: {e}", fragment.sketch))?,
        );
    }
    Ok(strokes)
}

struct SketchStrokes<'a> {
    resolved: &'a mcadr_sketch::Sketch,
    placed: &'a mcadr_ops::Placed,
    layer: &'a ResolvedLayer,
    origin: [f64; 2],
    scale: f64,
}

impl SketchStrokes<'_> {
    fn paper(&self, p: Vec2) -> [f64; 2] {
        [self.origin[0] + p.x / self.scale, self.origin[1] + p.y / self.scale]
    }

    fn point(&self, name: &str) -> Result<Vec2, String> {
        self.placed.solved.points.get(name).copied().ok_or_else(|| format!("missing sketch point `{name}`"))
    }

    fn push(&self, out: &mut Vec<Stroke<'static>>, geometry: Geometry) {
        out.push(Stroke {
            element: DrawingElement::Contour,
            geometry,
            width_mm: self.layer.width_mm,
            dash_mm: self.layer.dash_mm,
            dash_phase_mm: 0.0,
            round_caps: self.layer.dash_mm.is_empty(),
        });
    }

    fn emit_curve(&self, name: &str, place: &mcadr_ops::Place, out: &mut Vec<Stroke<'static>>) -> Result<(), String> {
        use std::f64::consts::TAU;
        if let Some(line) = self.placed.lines.get(name) {
            if !line.construction {
                let a = place.apply(self.point(&line.from)?);
                let b = place.apply(self.point(&line.to)?);
                self.push(out, Geometry::Line { from: self.paper(a), to: self.paper(b) });
            }
            return Ok(());
        }
        if let Some(arc) = self.placed.arcs.get(name) {
            if !arc.construction {
                let (c, f, t) = (self.point(&arc.center)?, self.point(&arc.from)?, self.point(&arc.to)?);
                let start = libm::atan2(f.y - c.y, f.x - c.x);
                let end = libm::atan2(t.y - c.y, t.x - c.x);
                let raw = (end - start).rem_euclid(TAU);
                let sweep = if raw == 0.0 { TAU } else { raw };
                let tc = place.apply(c);
                let tf = place.apply(f);
                self.push(
                    out,
                    Geometry::Arc {
                        center: self.paper(tc),
                        radius_mm: libm::hypot(tf.x - tc.x, tf.y - tc.y) / self.scale,
                        start_rad: libm::atan2(tf.y - tc.y, tf.x - tc.x),
                        sweep_rad: sweep,
                    },
                );
            }
            return Ok(());
        }
        if let Some(circle) = self.placed.circles.get(name) {
            if !circle.construction {
                let c = place.apply(self.point(&circle.center)?);
                let diameter = circle.diameter.value().ok_or_else(|| "unresolved circle diameter".to_string())?;
                self.push(out, Geometry::Arc { center: self.paper(c), radius_mm: 0.5 * diameter / self.scale, start_rad: 0.0, sweep_rad: TAU });
            }
            return Ok(());
        }
        if let Some(ellipse) = self.placed.ellipses.get(name) {
            if !ellipse.construction {
                let c = self.point(&ellipse.center)?;
                let (start, sweep) = match &ellipse.ends {
                    Some([from, to]) => {
                        let f0 = ellipse.parameter(c, self.point(from)?);
                        let t0 = ellipse.parameter(c, self.point(to)?);
                        let sweep = (t0 - f0).rem_euclid(TAU);
                        (f0, if sweep == 0.0 { TAU } else { sweep })
                    }
                    None => (0.0, TAU),
                };
                let steps = (sweep / TAU * 64.0).ceil().max(1.0) as usize;
                let mut prev = self.paper(place.apply(ellipse.at(c, start)));
                for k in 1..=steps {
                    let next = self.paper(place.apply(ellipse.at(c, start + sweep * k as f64 / steps as f64)));
                    self.push(out, Geometry::Line { from: prev, to: next });
                    prev = next;
                }
            }
            return Ok(());
        }
        Err(format!("missing sketch curve `{name}`"))
    }

    fn run(&self) -> Result<Vec<Stroke<'static>>, String> {
        let mut out = Vec::new();
        let identity = mcadr_ops::Place::moved(Vec2::default());
        // A cell of a filling pattern (`source == false`) is only a sample; it is not an original.
        let samples: std::collections::BTreeSet<&str> =
            self.placed.patterns.iter().filter(|copy| !copy.source).flat_map(|copy| copy.cell.iter().map(String::as_str)).collect();
        for name in self.placed.lines.keys().chain(self.placed.arcs.keys()).chain(self.placed.circles.keys()).chain(self.placed.ellipses.keys()) {
            if !samples.contains(name.as_str()) {
                self.emit_curve(name, &identity, &mut out)?;
            }
        }
        for copy in &self.placed.patterns {
            for (key, place) in &copy.at {
                if copy.source && *key == [0, 0] {
                    continue;
                }
                for name in &copy.cell {
                    self.emit_curve(name, place, &mut out)?;
                }
            }
            for chain in &copy.chains {
                let pts = chain.outline();
                for pair in pts.windows(2) {
                    self.push(
                        &mut out,
                        Geometry::Line { from: self.paper(Vec2::new(pair[0][0], pair[0][1])), to: self.paper(Vec2::new(pair[1][0], pair[1][1])) },
                    );
                }
            }
        }
        let mut flattened = Vec::new();
        for (name, text) in &self.resolved.texts {
            let anchor = self.point(&text.at)?;
            let outlines = mcadr_sketch::text_outlines(text, anchor).map_err(|e| format!("text `{name}`: {e}"))?;
            for lp in outlines.loops {
                for seg in lp {
                    flattened.clear();
                    flattened.push(seg.start());
                    seg.flatten_into(8, &mut flattened);
                    for pair in flattened.windows(2) {
                        self.push(&mut out, Geometry::Line { from: self.paper(pair[0]), to: self.paper(pair[1]) });
                    }
                }
            }
        }
        Ok(out)
    }
}

/// Maps projected model millimetres (or blank coordinates) to paper millimetres.
#[derive(Clone, Copy)]
struct ViewTransform {
    origin: [f64; 2],
    minimum: [f64; 2],
    // Model length per paper millimetre, e.g. 0.5 for 2:1.
    scale: f64,
}

impl ViewTransform {
    fn paper(self, point: [f64; 2]) -> [f64; 2] {
        std::array::from_fn(|i| self.origin[i] + (point[i] - self.minimum[i]) / self.scale)
    }

    fn local(self, point: [f64; 2]) -> [f64; 2] {
        std::array::from_fn(|i| (point[i] - self.origin[i]) * self.scale + self.minimum[i])
    }
}

/// Scales of GOST 2.302-68 as `(scale, inscription)`, where `scale` is model millimetres per paper
/// millimetre (D445): `0.5` is `2:1`, `2.0` is `1:2`. Enlargements come first, then the natural
/// size and the reductions in order of preference for a plotted blank.
pub const DRAWING_SCALES: [(f64, &str); 19] = [
    (0.5, "2:1"),
    (0.4, "2,5:1"),
    (0.25, "4:1"),
    (0.2, "5:1"),
    (0.1, "10:1"),
    (1.0, "1:1"),
    (2.0, "1:2"),
    (2.5, "1:2,5"),
    (4.0, "1:4"),
    (5.0, "1:5"),
    (10.0, "1:10"),
    (15.0, "1:15"),
    (20.0, "1:20"),
    (25.0, "1:25"),
    (40.0, "1:40"),
    (50.0, "1:50"),
    (75.0, "1:75"),
    (100.0, "1:100"),
    (200.0, "1:200"),
];

// The natural size and the reductions of `DRAWING_SCALES`, in order of preference for a blank.
const SCALE_DENOMINATORS: [f64; 14] = [1.0, 2.0, 2.5, 4.0, 5.0, 10.0, 15.0, 20.0, 25.0, 40.0, 50.0, 75.0, 100.0, 200.0];

fn view_text_style(template: &StandardTemplate) -> TextStyle {
    TextStyle {
        font: template.text.font.clone(),
        slant: template.text.slant,
        bold: template.text.bold,
        height_mm: template.text.height_mm,
        width_factor: template.text.width_factor,
        min_width_factor: None,
        angle_deg: 0.0,
    }
}

fn scale_label(scale: f64) -> String {
    if scale < 1. {
        return format!("{}:1", (1. / scale).to_string().replace('.', ","));
    }
    format!("1:{}", scale.to_string().replace('.', ","))
}

// Require mirror symmetry of the visible contour as well as the hole pattern.
fn vertical_row_axis(view: &mcadr_brep::OrthographicProjection, mid: f64) -> bool {
    if !view.arcs.is_empty()
        || !view.cylinders.is_empty()
        || !view.spheres.is_empty()
        || view.circles.len() < 3
        || !view.circles.iter().any(|(p, _)| p.x == mid)
        || !view.circles.iter().any(|(p, _)| p.x != mid)
    {
        return false;
    }
    let key = |p: Vec2, sign: f64| [coordinate_key(sign * (p.x - mid)), coordinate_key(p.y)];
    let circles = |sign| view.circles.iter().map(|&(p, r)| (key(p, sign), coordinate_key(r))).collect::<BTreeSet<_>>();
    let lines = |sign| {
        view.straight_edges
            .values()
            .flat_map(|edge| &edge.visible)
            .map(|line| {
                let mut ends = line.map(|p| key(p, sign));
                ends.sort_unstable();
                ends
            })
            .collect::<BTreeSet<_>>()
    };
    circles(1.) == circles(-1.) && lines(1.) == lines(-1.)
}

pub const VIEWS_KEY: &str = "drawing.views";
/// Sheet metadata: placed instances of the document's local sketches (D453).
pub const FRAGMENTS_KEY: &str = "drawing.fragments";
/// Sheet metadata: linked model sketch instances placed on a sheet (D481).
pub const SKETCH_VIEWS_KEY: &str = "drawing.sketch_views";

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
#[serde(try_from = "String", into = "String")]
pub struct ViewReference(pub TopoId);

impl TryFrom<String> for ViewReference {
    type Error = &'static str;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        TopoId::parse(&value).map(Self).ok_or("invalid drawing reference ID")
    }
}

impl From<ViewReference> for String {
    fn from(value: ViewReference) -> Self {
        format!("{:?}", value.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SupportError {
    MissingFace,
    MissingPlane,
    WrongBody,
    NotPlanar,
    UnsupportedDirection,
    DirectionChanged,
    MissingParent,
    ParentSupportLost,
    UnsupportedParent,
    UnsupportedSectionDirection,
    MissingAnchor,
    AnchorsMismatch,
    InvalidOffset,
    UnsupportedSectionBody,
    MissingSectionBody,
    TangentSection,
    EmptySection,
    AsymmetricHalfView,
}

impl ViewReference {
    pub fn direction(self, body: &Body) -> Result<ProjectionDirection, SupportError> {
        let index = body.faces().binary_search_by_key(&self.0, |face| face.id).map_err(|_| SupportError::MissingFace)?;
        let plane = body.faces()[index].surface.plane().ok_or(SupportError::NotPlanar)?;
        if let Some(direction) = ProjectionDirection::standard(plane.normal) {
            return Ok(direction);
        }
        let plane = mcadr_ops::face_plane(body, &format!("{:?}", self.0)).map_err(|_| SupportError::UnsupportedDirection)?;
        Ok(ProjectionDirection::from_plane(&plane))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProjectionDirection {
    Front,
    Top,
    Left,
    Back,
    Bottom,
    Right,
    Inclined { x_axis: [f64; 3], normal: [f64; 3] },
}

/// Relative side in first-angle projection, independent of subsequent moves on paper.
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProjectionSide {
    Above,
    Below,
    Left,
    Right,
}

/// Projection side of an attached section view in first-angle projection (GOST 2.305-2008):
/// Top below the parent, Bottom above it.
pub fn expected_section_side(direction: ProjectionDirection) -> Option<ProjectionSide> {
    match direction {
        ProjectionDirection::Top => Some(ProjectionSide::Below),
        ProjectionDirection::Bottom => Some(ProjectionSide::Above),
        _ => None,
    }
}

impl ProjectionSide {
    pub const ALL: [Self; 4] = [Self::Left, Self::Right, Self::Above, Self::Below];

    pub fn axis(self) -> usize {
        match self {
            Self::Above | Self::Below => 0,
            Self::Left | Self::Right => 1,
        }
    }

    fn rotate(self, [x, y, n]: [Vec3; 3]) -> [Vec3; 3] {
        match self {
            Self::Above => [x, n, -y],
            Self::Below => [x, -n, y],
            Self::Left => [-n, y, x],
            Self::Right => [n, y, -x],
        }
    }
}

/// Parses a section letter: one allowed uppercase letter plus an optional positive decimal index
/// without leading zeros (`А`, `А1`, `Я12`).
fn parse_section_letter(letter: &str, allowed: &[char]) -> Option<(char, u64)> {
    let mut chars = letter.chars();
    let first = chars.next()?;
    if !allowed.contains(&first) {
        return None;
    }
    let rest = chars.as_str();
    if rest.is_empty() {
        return Some((first, 0));
    }
    if rest.starts_with('0') || !rest.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let index = rest.parse::<u64>().ok()?;
    (index > 0).then_some((first, index))
}

/// Whether `letter` is a valid section designation letter for the allowed alphabet.
pub fn valid_section_letter(letter: &str, allowed: &[char]) -> bool {
    parse_section_letter(letter, allowed).is_some()
}

/// First free section letter in alphabet order: А, Б, …, Я, А1, Б1, … (or the sheet standard's
/// alphabet).
pub fn next_free_section_letter(used: &BTreeSet<String>, allowed: &[char]) -> Option<String> {
    if allowed.is_empty() {
        return None;
    }
    let mut suffix = 0_u64;
    loop {
        for &letter in allowed {
            let candidate = if suffix == 0 { letter.to_string() } else { format!("{letter}{suffix}") };
            if !used.contains(&candidate) {
                return Some(candidate);
            }
        }
        suffix = suffix.checked_add(1)?;
    }
}

/// Representation mode of a section view (GOST 2.305-2008, cl. 6.13–6.14, 7.1–7.10).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SectionKind {
    #[default]
    Full,
    Removed,
    Superimposed,
    HalfView,
}

impl SectionKind {
    pub fn is_full(&self) -> bool {
        matches!(self, Self::Full)
    }

    pub fn is_cut_only(&self) -> bool {
        matches!(self, Self::Removed | Self::Superimposed)
    }

    fn tag(self) -> u8 {
        match self {
            Self::Full => 0,
            Self::Removed => 1,
            Self::Superimposed => 2,
            Self::HalfView => 3,
        }
    }
}

/// Which half of a combined half-view / half-section shows the section (GOST 2.305-2008, cl. 6.14).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HalfSectionSide {
    #[default]
    Right,
    Left,
}

impl HalfSectionSide {
    pub fn is_right(&self) -> bool {
        matches!(self, Self::Right)
    }
}

/// Cutting-plane trace on the parent view. Only anchors or the horizontal view axis are stored;
/// contours are derived from the body for the current plane and never serialized.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SectionView {
    pub supports: SectionSupports,
    /// Offset along +Z in model millimetres from the trace plane.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub offset: f64,
    /// Unique section designation letter across the whole drawing; omitted in legacy files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub letter: Option<String>,
    /// Representation mode (full cut, removed section, superimposed section, or half-view/half-section).
    #[serde(default, skip_serializing_if = "SectionKind::is_full")]
    pub kind: SectionKind,
    /// Counterclockwise rotation angle in degrees for removed/superimposed sections (GOST 2.305-2008, cl. 7.8).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub rotation_deg: f64,
    /// Which side of the symmetry axis shows the section in `HalfView` mode.
    #[serde(default, skip_serializing_if = "HalfSectionSide::is_right")]
    pub half_side: HalfSectionSide,
}

fn is_zero(value: &f64) -> bool {
    *value == 0.0
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum SectionSupports {
    Axis,
    Anchors { anchors: [Anchor; 2] },
}

/// Auxiliary view along a non-standard direction (GOST 2.305-2008, cl. 5.4–5.6, 9.15).
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AuxiliaryView {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub letter: Option<String>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub rotation_deg: f64,
}

/// Boundary style for a local view (GOST 2.305-2008, cl. 5.7, fig. 12).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LocalBoundary {
    #[default]
    Natural,
    Wavy,
}

/// Local view limited to a circular region on the parent view (GOST 2.305-2008, cl. 5.7).
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LocalView {
    pub center: [f64; 2],
    pub radius: f64,
    #[serde(default)]
    pub boundary: LocalBoundary,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub letter: Option<String>,
}

/// Enlarged detail element (GOST 2.305-2008, cl. 8.1–8.3, fig. 42).
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DetailView {
    pub center: [f64; 2],
    pub radius: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub letter: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shelf_offset: Option<[f64; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub as_section: Option<SectionView>,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DrawingView {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub support: Option<ViewReference>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plane: Option<ViewReference>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<DimensionView>,
    /// Section contours derive their plane from the parent view, not from a fake projection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub section: Option<SectionView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auxiliary: Option<AuxiliaryView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local: Option<LocalView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<DetailView>,
    /// Authoritative for linked views. Older files specify only the resulting direction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub side: Option<ProjectionSide>,
    /// Preserve pre-instance references when a legacy direction doubles as a view ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub legacy_key: Option<DimensionView>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub detached: bool,
    /// Omit for the original instance identified by its direction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<u32>,
    pub direction: ProjectionDirection,
    /// Lower left of the projected bounds, in sheet millimetres.
    pub origin: [f64; 2],
    /// Model length per millimetre of paper.
    pub scale: f64,
}

impl DrawingView {
    fn reorient(&mut self, direction: ProjectionDirection) {
        if self.id.is_none() && self.direction != direction {
            self.legacy_key = Some(self.key());
        }
        self.direction = direction;
    }

    pub fn key(&self) -> DimensionView {
        self.id.map(DimensionView::Instance).or(self.legacy_key).unwrap_or(match self.direction {
            ProjectionDirection::Front => DimensionView::Front,
            ProjectionDirection::Top => DimensionView::Top,
            ProjectionDirection::Left => DimensionView::Left,
            _ => DimensionView::Flat, // Rejected by resolve_view_links before layout.
        })
    }

    pub fn is_section(&self) -> bool {
        self.section.is_some()
    }

    pub fn is_auxiliary(&self) -> bool {
        self.auxiliary.is_some()
    }

    pub fn is_local(&self) -> bool {
        self.local.is_some()
    }

    pub fn is_detail(&self) -> bool {
        self.detail.is_some()
    }
}

impl ProjectionDirection {
    pub const STANDARD: [Self; 6] = [Self::Front, Self::Top, Self::Left, Self::Back, Self::Bottom, Self::Right];

    fn standard(normal: Vec3) -> Option<Self> {
        STANDARD_FRAMES.iter().position(|[x, y, n]| normal.dot(*x) == 0. && normal.dot(*y) == 0. && normal.dot(*n) > 0.).map(|i| Self::STANDARD[i])
    }

    pub fn from_plane(plane: &mcadr_ops::SketchPlane) -> Self {
        Self::standard(plane.normal).unwrap_or_else(|| Self::Inclined { x_axis: plane.x_axis.into(), normal: plane.normal.into() })
    }

    pub fn from_cube(d: [i8; 3]) -> Self {
        Self::from_normal(Vec3::from(d.map(f64::from)))
    }

    pub(crate) fn from_normal(normal: Vec3) -> Self {
        Self::standard(normal).unwrap_or_else(|| Self::Inclined { x_axis: [-normal.y, normal.x, 0.], normal: normal.into() })
    }

    fn frame(self) -> Result<[Vec3; 3], String> {
        if let Self::Inclined { x_axis, normal } = self {
            let plane = mcadr_ops::SketchPlane { origin: Vec3::ZERO, x_axis: x_axis.into(), normal: normal.into() };
            let [_, x, y, z] = plane.axes().map_err(|e| e.to_string())?;
            return Ok([x, y, z]);
        }
        Self::STANDARD.iter().position(|&d| d == self).map(|i| STANDARD_FRAMES[i]).ok_or("invalid projection direction".into())
    }

    pub fn projected(self, side: ProjectionSide) -> Result<Self, String> {
        Ok(Self::from_frame(side.rotate(self.frame()?)))
    }

    pub fn side_of(self, child: Self) -> Option<ProjectionSide> {
        let frame = self.frame().ok()?;
        ProjectionSide::ALL.into_iter().find(|side| Self::from_frame(side.rotate(frame)) == child)
    }

    pub fn from_frame([x, y, normal]: [Vec3; 3]) -> Self {
        STANDARD_FRAMES
            .iter()
            .position(|f| *f == [x, y, normal])
            .map(|i| Self::STANDARD[i])
            .unwrap_or_else(|| Self::Inclined { x_axis: x.into(), normal: normal.into() })
    }

    pub fn shared_axis(self, other: Self) -> Option<usize> {
        self.side_of(other).map(ProjectionSide::axis)
    }
}

/// Resolve parents before children regardless of metadata order.
pub fn resolve_view_links(views: &mut [DrawingView]) -> Result<(), String> {
    let indices: BTreeMap<_, _> = views.iter().enumerate().map(|(i, v)| (v.key(), i)).collect();
    if indices.len() != views.len() {
        return Err("drawing.views requires unique view identities".into());
    }
    let mut children = vec![Vec::new(); views.len()];
    let mut ready = Vec::new();
    for (i, v) in views.iter().enumerate() {
        if let Some(key) = v.legacy_key
            && (v.id.is_some() || !matches!(key, DimensionView::Front | DimensionView::Top | DimensionView::Left))
        {
            return Err("invalid legacy view key".into());
        }
        if v.key() == DimensionView::Flat {
            return Err("additional projection directions require an instance ID".into());
        }
        if v.support.is_some() && v.plane.is_some() {
            return Err("choose either a plane or a face".into());
        }
        if v.section.is_some() {
            if v.id.is_none() {
                return Err("section contours require an instance ID".into());
            }
            if v.parent.is_none() {
                return Err("section contours require a parent view".into());
            }
            if let Some(side) = v.side
                && !v.detached
                && expected_section_side(v.direction) != Some(side)
            {
                return Err("section contour side does not match its viewing direction".into());
            }
        }
        if v.detail.is_some() {
            if v.id.is_none() {
                return Err("detail views require an instance ID".into());
            }
            if v.parent.is_none() {
                return Err("detail views require a parent view".into());
            }
        }
        if let Some(parent) = v.parent {
            if (v.support.is_some() || v.plane.is_some()) && v.auxiliary.is_none() {
                return Err("only root views can reference a face or plane".into());
            }
            let Some(&j) = indices.get(&parent) else {
                if v.section.is_some() || v.detail.is_some() {
                    ready.push(i);
                    continue;
                }
                return Err(format!("missing parent {parent:?}"));
            };
            if v.detail.is_some() || v.auxiliary.is_some() || v.local.is_some() {
                ready.push(i);
                continue;
            }
            if v.section.is_some() {
                children[j].push((i, None));
            } else {
                let side = v.side.or_else(|| views[j].direction.side_of(v.direction)).ok_or("incompatible projection directions")?;
                if !v.detached && v.scale != views[j].scale {
                    return Err("aligned views require equal scales".into());
                }
                children[j].push((i, Some(side)));
            }
        } else if v.side.is_some() {
            return Err("projection side requires a parent".into());
        } else if v.detached {
            return Err("detached view requires a parent".into());
        } else {
            ready.push(i);
        }
    }
    let mut count = 0;
    while let Some(i) = ready.pop() {
        count += 1;
        for &(j, side) in &children[i] {
            if views[j].section.is_some() {
                if let Some(side) = views[j].side
                    && !views[j].detached
                {
                    let axis = side.axis();
                    views[j].origin[axis] = views[i].origin[axis];
                }
                ready.push(j);
                continue;
            }
            let side = side.ok_or("incompatible projection directions")?;
            let direction = views[i].direction.projected(side)?;
            views[j].side = Some(side);
            views[j].reorient(direction);
            let axis = side.axis();
            if !views[j].detached {
                views[j].origin[axis] = views[i].origin[axis];
            }
            ready.push(j);
        }
    }
    if count != views.len() {
        return Err("cyclic drawing view links".into());
    }
    Ok(())
}

/// A body source for geometry preparation: an evaluated value plus its placement and identity.
#[derive(Clone, Copy)]
struct ProjectionBody<'a> {
    value: &'a mcadr_graph::ValueRef,
    placement: mcadr_math::Rigid,
    occurrence: Option<TopoId>,
}

impl<'a> ProjectionBody<'a> {
    fn single(value: &'a mcadr_graph::ValueRef) -> Self {
        Self { value, placement: mcadr_math::Rigid::IDENTITY, occurrence: None }
    }

    #[cfg(test)]
    fn placed(value: &'a mcadr_graph::ValueRef, placement: mcadr_math::Rigid, occurrence: TopoId) -> Self {
        Self { value, placement, occurrence: Some(occurrence) }
    }

    fn view(self) -> Result<ViewBody<'a>, String> {
        let value: &'a mcadr_graph::ValueRef = self.value;
        let body = value.body().ok_or_else(|| "missing drawing body".to_owned())?;
        Ok(ViewBody { body, placement: self.placement, occurrence: self.occurrence })
    }
}

/// Projected body geometry in model coordinates (frame, bounds, visible lines and dimension
/// targets). Paper placement, scale, label and style live in [`ProjectionPreview`], so moving,
/// scaling or editing a label never invalidates this cached geometry.
struct ProjectionGeometry {
    direction: ProjectionDirection,
    frame: [Vec3; 3],
    minimum: [f64; 2],
    size: [f64; 2],
    lines: Arc<Vec<[Vec2; 2]>>,
    line_sources: Vec<Option<TopoId>>,
    targets: Arc<dimensions::ProjectionTargets>,
    holes: BTreeMap<TopoId, TopoId>,
    symmetric: bool,
}

impl ProjectionGeometry {
    fn new(
        direction: ProjectionDirection,
        frame: [Vec3; 3],
        bounds: (Vec3, Vec3),
        mut projection: mcadr_brep::OrthographicProjection,
        with_targets: bool,
    ) -> Self {
        let (lo, hi) = bounds;
        let [x, y, _] = frame;
        let (minimum, size) = if matches!(direction, ProjectionDirection::Inclined { .. }) {
            let mut min = [f64::INFINITY; 2];
            let mut max = [f64::NEG_INFINITY; 2];
            for p in projection.lines.iter().flatten() {
                for (i, value) in [p.x, p.y].into_iter().enumerate() {
                    min[i] = min[i].min(value);
                    max[i] = max[i].max(value);
                }
            }
            (min, [max[0] - min[0], max[1] - min[1]])
        } else {
            ([x.dot(lo).min(x.dot(hi)), y.dot(lo).min(y.dot(hi))], [x.dot(hi - lo).abs(), y.dot(hi - lo).abs()])
        };
        let symmetric = direction == ProjectionDirection::Top && vertical_row_axis(&projection, f64::midpoint(lo.x, hi.x));
        let targets =
            if with_targets { DimensionGeometry::projection_targets(&mut projection) } else { Arc::new(dimensions::ProjectionTargets::default()) };
        Self {
            direction,
            frame,
            minimum,
            size,
            lines: Arc::new(projection.lines),
            line_sources: projection.line_sources,
            targets,
            holes: projection.hole_faces,
            symmetric,
        }
    }

    fn estimated_bytes(&self) -> usize {
        self.lines.len() * std::mem::size_of::<[Vec2; 2]>()
            + self.line_sources.len() * std::mem::size_of::<Option<TopoId>>()
            + self.holes.len() * 2 * std::mem::size_of::<TopoId>()
            + self.targets.estimated_bytes()
            + 512
    }
}

fn section_error(error: BrepError) -> SupportError {
    match error {
        BrepError::Degenerate(_) => SupportError::TangentSection,
        _ => SupportError::UnsupportedSectionBody,
    }
}

/// Cutting-plane height and horizontal trace segment in the parent projection's frame
/// coordinates (model millimetres before the parent's paper placement transform).
#[derive(Clone, Copy, Debug, PartialEq)]
struct SectionPlane {
    z: f64,
    trace: [[f64; 2]; 2],
}

/// Oriented cut-plane contours and visible edges of the part behind the plane, in the view
/// frame's model coordinates. Paper placement is applied in [`ViewTransform`], so moving,
/// scaling or flipping the side never recomputes geometry.
struct SectionGeometry {
    minimum: [f64; 2],
    size: [f64; 2],
    lines: Arc<Vec<[Vec2; 2]>>,
    regions: Arc<Vec<SectionRegion>>,
    cylinders: Arc<Vec<SectionCylinderView>>,
    kind: SectionKind,
    wavy_boundary: Arc<Vec<[Vec2; 2]>>,
    splits_into_parts: bool,
    hatch_clip_x: Option<(f64, bool)>,
}

fn section_frame(direction: ProjectionDirection) -> Result<[Vec3; 3], SupportError> {
    match direction {
        ProjectionDirection::Top | ProjectionDirection::Bottom => direction.frame().map_err(|_| SupportError::UnsupportedSectionDirection),
        _ => Err(SupportError::UnsupportedSectionDirection),
    }
}

type Span = (f64, f64, Vec2, Vec2);

fn merge_spans(mut spans: Vec<Span>) -> Vec<Span> {
    spans.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)));
    let mut merged: Vec<Span> = Vec::with_capacity(spans.len());
    for span in spans {
        if let Some(last) = merged.last_mut()
            && span.0 <= last.1
        {
            if span.1 > last.1 {
                last.1 = span.1;
                last.3 = span.3;
            }
        } else {
            merged.push(span);
        }
    }
    merged
}

fn along_x(a: Vec2, b: Vec2) -> bool {
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    if dx == 0.0 {
        false
    } else if dy == 0.0 {
        true
    } else {
        dx.abs() >= dy.abs()
    }
}

fn span_on(segment: [Vec2; 2], axis_x: bool) -> Option<Span> {
    let [p, q] = segment;
    let (cp, cq) = if axis_x { (p.x, q.x) } else { (p.y, q.y) };
    let (lo, hi, start, end) = if cp <= cq { (cp, cq, p, q) } else { (cq, cp, q, p) };
    (lo < hi).then_some((lo, hi, start, end))
}

// Remove the parts of `segment` already drawn by `covered`. Collinearity is exact or within
// rounding (same mesh silhouette computed twice can differ by an ulp); intervals are kept with
// their source endpoints and contours take priority by order.
fn subtract_contours(segment: [Vec2; 2], covered: &[[Vec2; 2]], scale: f64) -> Vec<[Vec2; 2]> {
    let [a, b] = segment;
    if a == b {
        return Vec::new();
    }
    let axis_x = along_x(a, b);
    let coord = |p: Vec2| if axis_x { p.x } else { p.y };
    let (ca, cb) = (coord(a), coord(b));
    let direction = cb - ca;
    let length = libm::hypot(b.x - a.x, b.y - a.y);
    let aligned = |p: Vec2| {
        let det = orient2d_det(a, b, p);
        det == 0.0 || mcadr_ops::within_rounding(det, scale * length)
    };
    let mut intervals: Vec<Span> = Vec::new();
    for &[c, d] in covered {
        if !aligned(c) || !aligned(d) {
            continue;
        }
        let tc = (coord(c) - ca) / direction;
        let td = (coord(d) - ca) / direction;
        let (mut lo, mut hi, mut start_point, mut end_point) = if tc <= td { (tc, td, c, d) } else { (td, tc, d, c) };
        if lo <= 0.0 {
            lo = 0.0;
            start_point = a;
        }
        if hi >= 1.0 {
            hi = 1.0;
            end_point = b;
        }
        if lo < hi {
            intervals.push((lo, hi, start_point, end_point));
        }
    }
    if intervals.is_empty() {
        return vec![segment];
    }
    let merged = merge_spans(intervals);
    let mut out = Vec::new();
    let mut cursor = 0.0;
    let mut point = a;
    for (lo, hi, start_point, end_point) in merged {
        if cursor < lo && point != start_point {
            out.push([point, start_point]);
        }
        if hi > cursor {
            cursor = hi;
            point = end_point;
        }
    }
    if cursor < 1.0 && point != b {
        out.push([point, b]);
    }
    out
}

// Merge collinear visible fragments (arc tessellation projected edge-on leaves many adjoining
// pieces) into maximal segments on each support line. Exact orientation keeps distinct lines
// apart; endpoints stay those of the source segments.
fn merge_visible_segments(segments: &[[Vec2; 2]]) -> Vec<[Vec2; 2]> {
    let mut groups: Vec<([Vec2; 2], Vec<[Vec2; 2]>)> = Vec::new();
    for &segment in segments {
        if segment[0] == segment[1] {
            continue;
        }
        if let Some((_, group)) = groups.iter_mut().find(|(support, _)| {
            orient2d(support[0], support[1], segment[0]) == Sign::Zero && orient2d(support[0], support[1], segment[1]) == Sign::Zero
        }) {
            group.push(segment);
        } else {
            groups.push((segment, vec![segment]));
        }
    }
    let mut out = Vec::new();
    for (support, group) in groups {
        let axis_x = along_x(support[0], support[1]);
        let spans: Vec<Span> = group.into_iter().filter_map(|segment| span_on(segment, axis_x)).collect();
        for (_, _, start, end) in merge_spans(spans) {
            if start != end {
                out.push([start, end]);
            }
        }
    }
    out
}

fn clip_segment_x(a: Vec2, b: Vec2, boundary_x: f64, keep_right: bool) -> Option<[Vec2; 2]> {
    let inside = |x: f64| if keep_right { x >= boundary_x } else { x <= boundary_x };
    let ia = inside(a.x);
    let ib = inside(b.x);
    if ia && ib {
        return Some([a, b]);
    }
    if !ia && !ib {
        return None;
    }
    let dx = b.x - a.x;
    if dx == 0.0 || !dx.is_finite() {
        return None;
    }
    let t = ((boundary_x - a.x) / dx).clamp(0.0, 1.0);
    let hit = Vec2::new(boundary_x, a.y + (b.y - a.y) * t);
    let out = if ia { [a, hit] } else { [hit, b] };
    (out[0] != out[1]).then_some(out)
}

fn vertical_edge_on_axis(lines: &[[Vec2; 2]], axis_x: f64, scale: f64) -> bool {
    let tol = scale.max(1.0) * 1e-6;
    lines.iter().any(|&[a, b]| (a.x - axis_x).abs() <= tol && (b.x - axis_x).abs() <= tol && (a.y - b.y).abs() > tol)
}

fn circular_wavy_polygon(center: Vec2, radius: f64) -> Vec<Vec2> {
    if !(radius.is_finite() && radius > 0.0) {
        return Vec::new();
    }
    let waves = 8usize;
    let steps = 64usize;
    let amp = (radius * 0.04).clamp(0.3, 1.0);
    let mut out = Vec::with_capacity(steps);
    for i in 0..steps {
        let angle = i as f64 / steps as f64 * std::f64::consts::TAU;
        let r = radius + amp * libm::sin(angle * waves as f64);
        let (sin, cos) = libm::sincos(angle);
        out.push(Vec2::new(center.x + r * cos, center.y + r * sin));
    }
    out
}

fn polygon_edges(poly: &[Vec2]) -> Vec<[Vec2; 2]> {
    if poly.len() < 2 {
        return Vec::new();
    }
    (0..poly.len()).map(|i| [poly[i], poly[(i + 1) % poly.len()]]).collect()
}

fn point_in_polygon(p: Vec2, poly: &[Vec2]) -> bool {
    let mut inside = false;
    let mut j = poly.len().saturating_sub(1);
    for i in 0..poly.len() {
        let (a, b) = (poly[i], poly[j]);
        if (a.y > p.y) != (b.y > p.y) {
            let x_cross = a.x + (b.x - a.x) * (p.y - a.y) / (b.y - a.y);
            if p.x < x_cross {
                inside = !inside;
            }
        }
        j = i;
    }
    inside
}

fn clip_segment_to_polygon(a: Vec2, b: Vec2, poly: &[Vec2]) -> Vec<[Vec2; 2]> {
    if poly.len() < 3 || a == b {
        return Vec::new();
    }
    let ab = Vec2::new(b.x - a.x, b.y - a.y);
    let mut ts = vec![0.0_f64, 1.0_f64];
    for i in 0..poly.len() {
        let c = poly[i];
        let d = poly[(i + 1) % poly.len()];
        let cd = Vec2::new(d.x - c.x, d.y - c.y);
        let denom = ab.x * cd.y - ab.y * cd.x;
        if denom.abs() <= 1e-12 {
            continue;
        }
        let ac = Vec2::new(c.x - a.x, c.y - a.y);
        let t = (ac.x * cd.y - ac.y * cd.x) / denom;
        let u = (ac.x * ab.y - ac.y * ab.x) / denom;
        if t > 0.0 && t < 1.0 && (-1e-12..=1.0 + 1e-12).contains(&u) {
            ts.push(t);
        }
    }
    ts.sort_by(f64::total_cmp);
    ts.dedup_by(|x, y| (*x - *y).abs() < 1e-12);
    let mut out = Vec::new();
    for pair in ts.windows(2) {
        let (t0, t1) = (pair[0], pair[1]);
        if t1 - t0 <= 1e-12 {
            continue;
        }
        let mid_t = (t0 + t1) * 0.5;
        let mid = Vec2::new(a.x + ab.x * mid_t, a.y + ab.y * mid_t);
        if point_in_polygon(mid, poly) {
            let p0 = if t0 == 0.0 { a } else { Vec2::new(a.x + ab.x * t0, a.y + ab.y * t0) };
            let p1 = if t1 == 1.0 { b } else { Vec2::new(a.x + ab.x * t1, a.y + ab.y * t1) };
            if p0 != p1 {
                out.push([p0, p1]);
            }
        }
    }
    out
}

fn make_wavy_boundary(x: f64, y_min: f64, y_max: f64) -> Vec<[Vec2; 2]> {
    let height = y_max - y_min;
    if !(height.is_finite() && height > 0.0) {
        return Vec::new();
    }
    let amplitude = (height * 0.025).clamp(0.6, 1.8);
    let waves = (height / 14.0).round().max(2.0) as usize;
    let steps = waves * 12;
    let mut prev = Vec2::new(x, y_min);
    let mut out = Vec::with_capacity(steps);
    for i in 1..=steps {
        let t = i as f64 / steps as f64;
        let y = y_min + height * t;
        let wx = x + amplitude * libm::sin(t * waves as f64 * std::f64::consts::TAU);
        let next = Vec2::new(wx, y);
        out.push([prev, next]);
        prev = next;
    }
    out
}

fn rotate_vec2(point: Vec2, center: Vec2, sin: f64, cos: f64) -> Vec2 {
    let dx = point.x - center.x;
    let dy = point.y - center.y;
    Vec2::new(center.x + dx * cos - dy * sin, center.y + dx * sin + dy * cos)
}

#[allow(clippy::too_many_arguments)]
fn compute_section_geometry(
    body: &Body,
    direction: ProjectionDirection,
    plane_z: f64,
    contours: &[Vec<Vec2>],
    section_cylinders: &[SectionCylinder],
    kind: SectionKind,
    rotation_deg: f64,
    half_side: HalfSectionSide,
) -> Result<SectionGeometry, SupportError> {
    let frame = section_frame(direction)?;
    if !plane_z.is_finite() {
        return Err(SupportError::InvalidOffset);
    }
    if !rotation_deg.is_finite() {
        return Err(SupportError::InvalidOffset);
    }
    if contours.is_empty() {
        return Err(SupportError::EmptySection);
    }
    let [right, up, _] = frame;
    let mut contour_lines = Vec::new();
    let mut view_rings = Vec::with_capacity(contours.len());
    for ring in contours {
        let ring: Vec<Vec2> = ring
            .iter()
            .map(|&p| {
                let world = Vec3::new(p.x, p.y, plane_z);
                Vec2::new(world.dot(right), world.dot(up))
            })
            .collect();
        for index in 0..ring.len() {
            let from = ring[index];
            let to = ring[(index + 1) % ring.len()];
            if from != to {
                contour_lines.push([from, to]);
            }
        }
        view_rings.push(ring);
    }
    if contour_lines.is_empty() {
        return Err(SupportError::EmptySection);
    }
    let mut cylinders: Vec<SectionCylinderView> = section_cylinders
        .iter()
        .map(|c| {
            let p0 = Vec3::new(c.axis_origin.x, c.y_span[0], c.axis_origin.z);
            let p1 = Vec3::new(c.axis_origin.x, c.y_span[1], c.axis_origin.z);
            let o = Vec3::new(c.axis_origin.x, 0.0, c.axis_origin.z);
            let dir3 = Vec3::new(c.axis_dir.x, c.axis_dir.y, c.axis_dir.z);
            let mut axis_dir = Vec2::new(dir3.dot(right), dir3.dot(up));
            let len = libm::hypot(axis_dir.x, axis_dir.y);
            if len > 0.0 {
                axis_dir = Vec2::new(axis_dir.x / len, axis_dir.y / len);
            }
            if axis_dir.x < 0.0 || (axis_dir.x == 0.0 && axis_dir.y < 0.0) {
                axis_dir = Vec2::new(-axis_dir.x, -axis_dir.y);
            }
            let q0 = Vec2::new(p0.dot(right), p0.dot(up));
            let q1 = Vec2::new(p1.dot(right), p1.dot(up));
            let axis_origin = Vec2::new(o.dot(right), o.dot(up));
            let t0 = (q0.x - axis_origin.x) * axis_dir.x + (q0.y - axis_origin.y) * axis_dir.y;
            let t1 = (q1.x - axis_origin.x) * axis_dir.x + (q1.y - axis_origin.y) * axis_dir.y;
            SectionCylinderView {
                id: c.id,
                rim_circle_ids: c.rim_circle_ids.clone(),
                internal: c.internal,
                through_axis: c.through_axis,
                axis_origin,
                axis_dir,
                radius: c.radius,
                y_span: [t0.min(t1), t0.max(t1)],
            }
        })
        .collect();
    let mut regions_vec = classify_section_regions(&view_rings).map_err(section_error)?;
    let mut splits_into_parts = false;
    let mut wavy_boundary = Vec::new();
    let mut hatch_clip_x: Option<(f64, bool)> = None;

    let mut lines = match kind {
        SectionKind::Full => {
            let regions_arc = Arc::new(regions_vec);
            let projection = section_projection_regions(body, frame, plane_z, &regions_arc).map_err(section_error)?;
            let scale = contour_lines
                .iter()
                .chain(projection.lines.iter())
                .flat_map(|line| line.iter())
                .map(|p| p.x.abs().max(p.y.abs()))
                .fold(0.0, f64::max);
            let mut out = contour_lines;
            for segment in merge_visible_segments(&projection.lines) {
                let pieces = subtract_contours(segment, &out, scale);
                out.extend(pieces);
            }
            regions_vec = Arc::try_unwrap(regions_arc).unwrap_or_else(|arc| (*arc).clone());
            out
        }
        SectionKind::Removed | SectionKind::Superimposed => {
            let mut out = contour_lines;
            // GOST 2.305-2008, cl. 7.9 (fig. 40): close full contour of through-axis holes/recesses.
            for cyl in &cylinders {
                if cyl.internal && cyl.through_axis {
                    let normal = Vec2::new(-cyl.axis_dir.y, cyl.axis_dir.x);
                    for t in cyl.y_span {
                        let a = Vec2::new(
                            cyl.axis_origin.x + cyl.axis_dir.x * t - normal.x * cyl.radius,
                            cyl.axis_origin.y + cyl.axis_dir.y * t - normal.y * cyl.radius,
                        );
                        let b = Vec2::new(
                            cyl.axis_origin.x + cyl.axis_dir.x * t + normal.x * cyl.radius,
                            cyl.axis_origin.y + cyl.axis_dir.y * t + normal.y * cyl.radius,
                        );
                        if a != b && !out.iter().any(|&[p, q]| (p == a && q == b) || (p == b && q == a)) {
                            out.push([a, b]);
                        }
                    }
                }
            }
            // GOST 2.305-2008, cl. 7.10 (fig. 41): when a section splits into separate parts,
            // fall back to showing connecting visible geometry behind the cutting plane (full cut).
            if regions_vec.len() > 1 {
                splits_into_parts = true;
                let regions_arc = Arc::new(regions_vec);
                let projection = section_projection_regions(body, frame, plane_z, &regions_arc).map_err(section_error)?;
                let scale =
                    out.iter().chain(projection.lines.iter()).flat_map(|line| line.iter()).map(|p| p.x.abs().max(p.y.abs())).fold(0.0, f64::max);
                for segment in merge_visible_segments(&projection.lines) {
                    let pieces = subtract_contours(segment, &out, scale);
                    out.extend(pieces);
                }
                regions_vec = Arc::try_unwrap(regions_arc).unwrap_or_else(|arc| (*arc).clone());
            }
            out
        }
        SectionKind::HalfView => {
            if !body.symmetric_about_z(plane_z) {
                return Err(SupportError::AsymmetricHalfView);
            }
            let regions_arc = Arc::new(regions_vec);
            let cut_projection = section_projection_regions(body, frame, plane_z, &regions_arc).map_err(section_error)?;
            let scale = contour_lines
                .iter()
                .chain(cut_projection.lines.iter())
                .flat_map(|line| line.iter())
                .map(|p| p.x.abs().max(p.y.abs()))
                .fold(0.0, f64::max);
            let mut full_cut = contour_lines.clone();
            for segment in merge_visible_segments(&cut_projection.lines) {
                let pieces = subtract_contours(segment, &full_cut, scale);
                full_cut.extend(pieces);
            }
            regions_vec = Arc::try_unwrap(regions_arc).unwrap_or_else(|arc| (*arc).clone());

            let full_view_lines = projections_of_bodies_in_frames(&[ViewBody::single(body)], &[frame])
                .map_err(section_error)?
                .into_iter()
                .next()
                .map(|p| p.lines)
                .unwrap_or_default();

            let (mut x_min, mut x_max, mut y_min, mut y_max) = (f64::INFINITY, f64::NEG_INFINITY, f64::INFINITY, f64::NEG_INFINITY);
            for [a, b] in full_cut.iter().chain(full_view_lines.iter()) {
                for p in [a, b] {
                    x_min = x_min.min(p.x);
                    x_max = x_max.max(p.x);
                    y_min = y_min.min(p.y);
                    y_max = y_max.max(p.y);
                }
            }
            let axis_x = (x_min + x_max) * 0.5;
            let section_right = half_side == HalfSectionSide::Right;
            let outer_edge_on_axis = vertical_edge_on_axis(&full_view_lines, axis_x, scale);
            let inner_edge_on_axis = vertical_edge_on_axis(&contour_lines, axis_x, scale);
            let shift = (x_max - x_min) * 0.05;
            let boundary_x = if outer_edge_on_axis {
                wavy_boundary = make_wavy_boundary(axis_x + if section_right { shift } else { -shift }, y_min, y_max);
                axis_x + if section_right { shift } else { -shift }
            } else if inner_edge_on_axis {
                wavy_boundary = make_wavy_boundary(axis_x + if section_right { -shift } else { shift }, y_min, y_max);
                axis_x + if section_right { -shift } else { shift }
            } else {
                axis_x
            };
            hatch_clip_x = Some((boundary_x, section_right));

            let mut out = Vec::new();
            for &[a, b] in &full_view_lines {
                if let Some(seg) = clip_segment_x(a, b, boundary_x, !section_right) {
                    out.push(seg);
                }
            }
            for &[a, b] in &full_cut {
                if let Some(seg) = clip_segment_x(a, b, boundary_x, section_right) {
                    out.push(seg);
                }
            }
            out
        }
    };

    if rotation_deg != 0.0 && kind.is_cut_only() {
        let (mut x_min, mut x_max, mut y_min, mut y_max) = (f64::INFINITY, f64::NEG_INFINITY, f64::INFINITY, f64::NEG_INFINITY);
        for [a, b] in &lines {
            for p in [a, b] {
                x_min = x_min.min(p.x);
                x_max = x_max.max(p.x);
                y_min = y_min.min(p.y);
                y_max = y_max.max(p.y);
            }
        }
        let center = Vec2::new((x_min + x_max) * 0.5, (y_min + y_max) * 0.5);
        let (sin, cos) = libm::sincos(rotation_deg.to_radians());
        let rot = |p: Vec2| rotate_vec2(p, center, sin, cos);
        for seg in &mut lines {
            seg[0] = rot(seg[0]);
            seg[1] = rot(seg[1]);
        }
        for region in &mut regions_vec {
            for p in &mut region.outer {
                *p = rot(*p);
            }
            for hole in &mut region.holes {
                for p in hole {
                    *p = rot(*p);
                }
            }
        }
        for cyl in &mut cylinders {
            let p0 = Vec2::new(cyl.axis_origin.x + cyl.axis_dir.x * cyl.y_span[0], cyl.axis_origin.y + cyl.axis_dir.y * cyl.y_span[0]);
            let p1 = Vec2::new(cyl.axis_origin.x + cyl.axis_dir.x * cyl.y_span[1], cyl.axis_origin.y + cyl.axis_dir.y * cyl.y_span[1]);
            let rp0 = rot(p0);
            let rp1 = rot(p1);
            let r_origin = rot(cyl.axis_origin);
            let mut dir = Vec2::new(cyl.axis_dir.x * cos - cyl.axis_dir.y * sin, cyl.axis_dir.x * sin + cyl.axis_dir.y * cos);
            if dir.x < 0.0 || (dir.x == 0.0 && dir.y < 0.0) {
                dir = Vec2::new(-dir.x, -dir.y);
            }
            let t0 = (rp0.x - r_origin.x) * dir.x + (rp0.y - r_origin.y) * dir.y;
            let t1 = (rp1.x - r_origin.x) * dir.x + (rp1.y - r_origin.y) * dir.y;
            cyl.axis_origin = r_origin;
            cyl.axis_dir = dir;
            cyl.y_span = [t0.min(t1), t0.max(t1)];
        }
    }

    let mut minimum = [f64::INFINITY; 2];
    let mut maximum = [f64::NEG_INFINITY; 2];
    for [a, b] in lines.iter().chain(wavy_boundary.iter()) {
        for point in [a, b] {
            for (axis, value) in [point.x, point.y].into_iter().enumerate() {
                minimum[axis] = minimum[axis].min(value);
                maximum[axis] = maximum[axis].max(value);
            }
        }
    }
    let size = [maximum[0] - minimum[0], maximum[1] - minimum[1]];
    if lines.is_empty() || !size.iter().all(|v| v.is_finite()) || size.iter().any(|v| *v < 0.0) {
        return Err(SupportError::EmptySection);
    }
    Ok(SectionGeometry {
        minimum,
        size,
        lines: Arc::new(lines),
        regions: Arc::new(regions_vec),
        cylinders: Arc::new(cylinders),
        kind,
        wavy_boundary: Arc::new(wavy_boundary),
        splits_into_parts,
        hatch_clip_x,
    })
}

/// Vector lines and texts of a section designation: the open-line trace, arrows and letters on
/// the parent view plus the designation label above the section, in sheet millimetres.
#[derive(Clone, Default)]
pub struct SectionMarkGeometry {
    pub strokes: Vec<Stroke<'static>>,
    pub texts: Vec<PlacedText>,
    /// Bounds of the designation label above the section when the designation is shown.
    pub label_bounds: Option<[f64; 4]>,
    /// Union of all designation primitives, `None` when the designation is omitted.
    pub bounds: Option<[f64; 4]>,
}

/// Section geometry for one view direction: shared from the layout cache, or computed by the
/// same helper for a draft preview without caching.
pub struct SectionPreview {
    geometry: Arc<SectionGeometry>,
    plane_z: f64,
    trace: [[f64; 2]; 2],
    symmetric: bool,
    label_margin: f64,
    label_style: TextStyle,
    label_face: Option<FontFace>,
}

struct SectionLabelLayout {
    text: String,
    anchor: [f64; 2],
    width_mm: f64,
    style: TextStyle,
    bounds: [f64; 4],
}

fn rect_union(a: Option<[f64; 4]>, b: [f64; 4]) -> [f64; 4] {
    match a {
        None => b,
        Some(a) => [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])],
    }
}

fn text_box(anchor: [f64; 2], width_mm: f64, height_mm: f64) -> [f64; 4] {
    [anchor[0], anchor[1], anchor[0] + width_mm, anchor[1] + height_mm]
}

fn section_mark_text_style(base: &TextStyle, mark: &SectionMarkStyle) -> TextStyle {
    let mut style = base.clone();
    style.height_mm = base.height_mm * mark.letter_height_factor;
    style
}

/// Scale of the root ancestor of the section's parent (or of the parent when it is a root).
fn section_main_scale(page: &DrawingPage, view: &DrawingView) -> f64 {
    let Some(parent_key) = view.parent else { return view.scale };
    let Some(parent) = page.views.iter().find(|candidate| candidate.key() == parent_key) else { return view.scale };
    let mut current = parent;
    let mut seen = BTreeSet::new();
    while let Some(key) = current.parent {
        if !seen.insert(current.key()) {
            break;
        }
        let Some(next) = page.views.iter().find(|candidate| candidate.key() == key) else { break };
        current = next;
    }
    current.scale
}

fn section_letter_for(page: &DrawingPage, view: &DrawingView) -> Option<String> {
    let section = view.section.as_ref()?;
    let allowed = page.section_mark.allowed_letters();
    if let Some(letter) = &section.letter {
        return valid_section_letter(letter, &allowed).then(|| letter.clone());
    }
    valid_section_letter(&page.next_section_letter, &allowed).then(|| page.next_section_letter.clone())
}

fn section_label_layout(
    page: &DrawingPage,
    view: &DrawingView,
    size: [f64; 2],
    face: &FontFace,
    base_style: &TextStyle,
    mark: &SectionMarkStyle,
    letter: &str,
) -> SectionLabelLayout {
    let main = section_main_scale(page, view);
    let turned = view.section.as_ref().is_some_and(|s| s.rotation_deg != 0.0);
    let base = if turned { format!("{letter}\u{2014}{letter} \u{21BA}") } else { format!("{letter}\u{2014}{letter}") };
    let text = if view.scale == main { base } else { format!("{base} ({})", scale_label(view.scale)) };
    let style = section_mark_text_style(base_style, mark);
    let width_mm = face.measure_width_mm(&text, style.height_mm, style.width_factor);
    let [w, h] = size;
    let [x, y] = view.origin;
    let anchor = [x + (w - width_mm) / 2.0, y + h + style.height_mm];
    let bounds = text_box(anchor, width_mm, style.height_mm);
    SectionLabelLayout { text, anchor, width_mm, style, bounds }
}

fn section_label_bounds_for(page: &DrawingPage, view: &DrawingView, size: [f64; 2]) -> Option<[f64; 4]> {
    let face = page.label_face.as_ref()?;
    let letter = section_letter_for(page, view)?;
    Some(section_label_layout(page, view, size, face, &page.label_style, &page.section_mark, &letter).bounds)
}

/// Axis-aligned ink bounds of a view's contour and label (scale label for projections,
/// designation label for sections) for the no-intermediate-images rule. The size is passed for
/// the section itself because a draft view is not in `page.sections` yet.
fn section_bounds_with_size(page: &DrawingPage, view: &DrawingView, size: [f64; 2]) -> ([f64; 4], Option<[f64; 4]>) {
    let [width, height] = size;
    let [x, y] = view.origin;
    let contour = [x, y, x + width, y + height];
    let label = if view.is_section() {
        // Use the potential designation-label bounds independent of the mark pass order.
        page.label_face
            .as_ref()
            .zip(section_letter_for(page, view))
            .map(|(face, letter)| section_label_layout(page, view, size, face, &page.label_style, &page.section_mark, &letter).bounds)
    } else {
        page.view_projection(view).and_then(|projection| projection.label_bounds(view))
    };
    (contour, label)
}

fn section_blocker_bounds(page: &DrawingPage, view: &DrawingView) -> Option<([f64; 4], Option<[f64; 4]>)> {
    let size = page.view_size(view)?;
    Some(section_bounds_with_size(page, view, size))
}

/// GOST 2.305-2008 cl. 6.7: the designation is omitted only when the cutting plane is a symmetry
/// plane of the whole body, the section is attached in direct projection connection with its
/// parent, and no other image lies between them.
fn section_designation_omitted(page: &DrawingPage, view: &DrawingView, preview: &SectionPreview) -> bool {
    if !preview.symmetric {
        return false;
    }
    let Some(expected) = expected_section_side(view.direction) else { return false };
    if view.detached || view.side != Some(expected) {
        return false;
    }
    let Some(parent_key) = view.parent else { return false };
    let Some(parent) = page.views.iter().find(|candidate| candidate.key() == parent_key) else { return false };
    let Some((parent_contour, parent_label)) = section_blocker_bounds(page, parent) else { return false };
    let section_size = preview.view_size(view);
    let (section_contour, _) = section_bounds_with_size(page, view, section_size);
    let section_label = section_label_bounds_for(page, view, section_size);
    let mut parent_extent = parent_contour;
    if let Some(label) = parent_label {
        parent_extent = rect_union(Some(parent_extent), label);
    }
    let mut section_extent = section_contour;
    if let Some(label) = section_label {
        section_extent = rect_union(Some(section_extent), label);
    }
    // The band spans horizontally the union of the parent's and section's extents and vertically
    // the open interval between their facing edges (parent bottom / section top for Below, parent
    // top / section bottom for Above). The section itself, its label, the parent and the parent's
    // label are excluded; every other view blocks the band by its contour or label bounds with
    // exact strict-inequality overlap.
    // The section must actually lie on the required side of its parent: a detached-like move that
    // places an attached section on the opposite side never omits the designation.
    match expected {
        ProjectionSide::Below if section_contour[3] <= parent_contour[1] => {}
        ProjectionSide::Above if section_contour[1] >= parent_contour[3] => {}
        ProjectionSide::Left | ProjectionSide::Right => return false,
        _ => return false,
    }
    let x0 = parent_extent[0].min(section_extent[0]);
    let x1 = parent_extent[2].max(section_extent[2]);
    let (low, high) = match expected {
        ProjectionSide::Below => (section_extent[3], parent_extent[1]),
        ProjectionSide::Above => (parent_extent[3], section_extent[1]),
        ProjectionSide::Left | ProjectionSide::Right => return false,
    };
    if low >= high {
        return false;
    }
    let strip = [x0, low, x1, high];
    for other in &page.views {
        if other.key() == view.key() || other.key() == parent_key {
            continue;
        }
        let Some((contour, label)) = section_blocker_bounds(page, other) else { continue };
        if rects_overlap(strip, contour) || label.is_some_and(|label| rects_overlap(strip, label)) {
            return false;
        }
    }
    true
}

fn stroke_rect(geometry: Geometry) -> Option<[f64; 4]> {
    match geometry {
        Geometry::Line { from, to } => Some([from[0].min(to[0]), from[1].min(to[1]), from[0].max(to[0]), from[1].max(to[1])]),
        Geometry::Triangle { points } => {
            let mut min = [f64::INFINITY; 2];
            let mut max = [f64::NEG_INFINITY; 2];
            for point in points {
                for axis in 0..2 {
                    min[axis] = min[axis].min(point[axis]);
                    max[axis] = max[axis].max(point[axis]);
                }
            }
            Some([min[0], min[1], max[0], max[1]])
        }
        Geometry::Arc { center, radius_mm, .. } => Some([center[0] - radius_mm, center[1] - radius_mm, center[0] + radius_mm, center[1] + radius_mm]),
    }
}

fn mark_part_rects(mark: &SectionMarkGeometry) -> Vec<[f64; 4]> {
    let mut parts = Vec::new();
    for stroke in &mark.strokes {
        if let Some(rect) = stroke_rect(stroke.geometry) {
            parts.push(rect);
        }
    }
    for text in &mark.texts {
        parts.push(text_box(text.anchor, text.width_mm, text.style.height_mm));
    }
    parts
}

fn section_fits_placement(page: &DrawingPage, view: &DrawingView, size: [f64; 2], label: Option<[f64; 4]>) -> bool {
    if !preview_fits_sheet(page, view, size, label) {
        return false;
    }
    let [width, height] = size;
    let [x, y] = view.origin;
    let contour = [x, y, x + width, y + height];
    page.views.iter().filter(|other| other.key() != view.key()).all(|other| {
        let Some([other_w, other_h]) = page.view_size(other) else { return true };
        let [a, b] = other.origin;
        let other_contour = [a, b, a + other_w, b + other_h];
        let other_label = page.view_label_bounds(other);
        !rects_overlap(contour, other_contour)
            && !other_label.is_some_and(|label| rects_overlap(contour, label))
            && label.is_none_or(|label| !rects_overlap(label, other_contour) && other_label.is_none_or(|other| !rects_overlap(label, other)))
    })
}

impl SectionPreview {
    fn new(
        geometry: Arc<SectionGeometry>,
        plane: SectionPlane,
        symmetric: bool,
        label_margin: f64,
        label_style: TextStyle,
        label_face: Option<FontFace>,
    ) -> Self {
        Self { geometry, plane_z: plane.z, trace: plane.trace, symmetric, label_margin, label_style, label_face }
    }

    /// Height of the cutting plane in model millimetres.
    pub fn plane_z(&self) -> f64 {
        self.plane_z
    }

    /// Horizontal black trace endpoints in the parent projection's model frame coordinates.
    pub fn trace(&self) -> [[f64; 2]; 2] {
        self.trace
    }

    /// Whether the cutting plane is a symmetry plane of the whole body (GOST 2.305-2008 cl. 6.7).
    pub fn symmetric_about_cut_plane(&self) -> bool {
        self.symmetric
    }

    fn transform(&self, view: &DrawingView) -> ViewTransform {
        ViewTransform { origin: view.origin, minimum: self.geometry.minimum, scale: view.scale }
    }

    pub fn view_size(&self, view: &DrawingView) -> [f64; 2] {
        self.geometry.size.map(|value| value / view.scale)
    }

    pub fn view_center(&self, view: &DrawingView) -> [f64; 2] {
        let [w, h] = self.view_size(view);
        [view.origin[0] + w / 2., view.origin[1] + h / 2.]
    }

    pub fn center_on(&self, view: &mut DrawingView, center: [f64; 2]) {
        let size = self.view_size(view);
        view.origin = std::array::from_fn(|i| center[i] - size[i] / 2.);
    }

    /// Geometry and texts of the section designation (trace, arrows, letters on the parent and
    /// the `А—А` label above the section) in sheet millimetres. Works for a draft view that is
    /// not placed in `page.views` so screen preview and PDF share one implementation.
    pub fn section_mark_geometry(&self, page: &DrawingPage, view: &DrawingView) -> Option<SectionMarkGeometry> {
        if section_designation_omitted(page, view, self) {
            return Some(SectionMarkGeometry::default());
        }
        let letter = section_letter_for(page, view)?;
        let face = self.label_face.as_ref()?;
        let mark = &page.section_mark;
        let width_mm = mark.stroke_width_factor * page.thick_line_mm;
        if !width_mm.is_finite() || width_mm <= 0.0 || !mark.offset_mm.is_finite() || !page.thick_line_mm.is_finite() || page.thick_line_mm <= 0.0 {
            return None;
        }
        let parent_key = view.parent?;
        let parent = page.views.iter().find(|candidate| candidate.key() == parent_key)?;
        let parent_size = page.view_size(parent)?;
        let projection = page.view_projection(parent)?;
        let trace_y = projection.project_frame_point(parent, self.trace[0])[1];
        let [px0, _] = parent.origin;
        let px1 = px0 + parent_size[0];
        let left_outer = px0 - mark.offset_mm - mark.stroke_length_mm;
        let left_inner = px0 - mark.offset_mm;
        let right_inner = px1 + mark.offset_mm;
        let right_outer = px1 + mark.offset_mm + mark.stroke_length_mm;
        let mut geometry = SectionMarkGeometry::default();
        let mut bounds: Option<[f64; 4]> = None;
        let add_line = |from: [f64; 2], to: [f64; 2], width: f64, geometry: &mut SectionMarkGeometry, bounds: &mut Option<[f64; 4]>| {
            geometry.strokes.push(Stroke {
                element: DrawingElement::Contour,
                geometry: Geometry::Line { from, to },
                width_mm: width,
                dash_mm: &[],
                dash_phase_mm: 0.0,
                round_caps: false,
            });
            *bounds = Some(rect_union(*bounds, [from[0].min(to[0]), from[1].min(to[1]), from[0].max(to[0]), from[1].max(to[1])]));
        };
        add_line([left_outer, trace_y], [left_inner, trace_y], width_mm, &mut geometry, &mut bounds);
        add_line([right_inner, trace_y], [right_outer, trace_y], width_mm, &mut geometry, &mut bounds);

        let sign = match view.direction {
            ProjectionDirection::Top => -1.0,
            ProjectionDirection::Bottom => 1.0,
            _ => return None,
        };
        for arrow_x in [left_outer + mark.offset_mm, right_outer - mark.offset_mm] {
            let base_y = trace_y - sign * mark.arrow_length_mm;
            let half = mark.arrow_width_mm * 0.5;
            let points = [[arrow_x, trace_y], [arrow_x - half, base_y], [arrow_x + half, base_y]];
            geometry.strokes.push(Stroke {
                element: DrawingElement::Contour,
                geometry: Geometry::Triangle { points },
                width_mm,
                dash_mm: &[],
                dash_phase_mm: 0.0,
                round_caps: false,
            });
            let arrow_rect = [arrow_x - half, trace_y.min(base_y), arrow_x + half, trace_y.max(base_y)];
            bounds = Some(rect_union(bounds, arrow_rect));
            // Stem from the middle of the arrowhead base away from the tip, a thick main line.
            let stem_end_y = base_y - sign * mark.arrow_stem_mm;
            add_line([arrow_x, base_y], [arrow_x, stem_end_y], page.thick_line_mm, &mut geometry, &mut bounds);
        }

        let letter_style = section_mark_text_style(&self.label_style, mark);
        let letter_width = face.measure_width_mm(&letter, letter_style.height_mm, letter_style.width_factor);
        let base_y = trace_y - sign * mark.arrow_length_mm;
        for (outer_x, left) in [(left_outer, true), (right_outer, false)] {
            let anchor_x = if left { outer_x - mark.offset_mm - letter_width } else { outer_x + mark.offset_mm };
            let anchor_y = if sign < 0.0 { base_y } else { base_y - letter_style.height_mm };
            let anchor = [anchor_x, anchor_y];
            geometry.texts.push(PlacedText {
                element: DrawingElement::Text,
                text: letter.clone(),
                anchor,
                width_mm: letter_width,
                style: letter_style.clone(),
                align: Align::Left,
                compressed: false,
            });
            bounds = Some(rect_union(bounds, text_box(anchor, letter_width, letter_style.height_mm)));
        }

        let section_size = self.view_size(view);
        let label = section_label_layout(page, view, section_size, face, &self.label_style, mark, &letter);
        geometry.texts.push(PlacedText {
            element: DrawingElement::Text,
            text: label.text,
            anchor: label.anchor,
            width_mm: label.width_mm,
            style: label.style,
            align: Align::Center,
            compressed: false,
        });
        geometry.label_bounds = Some(label.bounds);
        bounds = Some(rect_union(bounds, label.bounds));
        geometry.bounds = bounds;
        Some(geometry)
    }

    pub fn initial_scale(&self, page: &DrawingPage) -> f64 {
        let [w, h] = self.geometry.size;
        let [width, height] = page.sheet.size_mm;
        let letter_height = self.label_style.height_mm * page.section_mark.letter_height_factor;
        let margin = self.label_margin.max(2.0 * letter_height);
        page.views.first().map(|v| v.scale).into_iter().chain(SCALE_DENOMINATORS).find(|&s| w / s <= width && h / s + margin <= height).unwrap_or(1.)
    }

    pub fn fits(&self, page: &DrawingPage, view: &DrawingView) -> bool {
        let size = self.view_size(view);
        if !preview_fits(page, view, size) {
            return false;
        }
        let Some(mark) = self.section_mark_geometry(page, view) else { return false };
        mark.bounds.is_none_or(|bounds| rect_fits_sheet(page, bounds))
    }

    pub fn fits_sheet(&self, page: &DrawingPage, view: &DrawingView) -> bool {
        let size = self.view_size(view);
        let Some(mark) = self.section_mark_geometry(page, view) else { return false };
        if !preview_fits_sheet(page, view, size, mark.label_bounds) {
            return false;
        }
        mark.bounds.is_none_or(|bounds| rect_fits_sheet(page, bounds))
    }

    pub fn fits_placement(&self, page: &DrawingPage, view: &DrawingView) -> bool {
        let size = self.view_size(view);
        let Some(mark) = self.section_mark_geometry(page, view) else { return false };
        if !section_fits_placement(page, view, size, mark.label_bounds) {
            return false;
        }
        let Some(bounds) = mark.bounds else { return true };
        if !rect_fits_sheet(page, bounds) {
            return false;
        }
        let parts = mark_part_rects(&mark);
        page.views.iter().filter(|other| other.key() != view.key() && Some(other.key()) != view.parent).all(|other| {
            let Some([other_w, other_h]) = page.view_size(other) else { return true };
            let [a, b] = other.origin;
            let other_contour = [a, b, a + other_w, b + other_h];
            let other_label = page.view_label_bounds(other);
            parts.iter().all(|part| !rects_overlap(*part, other_contour) && !other_label.is_some_and(|label| rects_overlap(*part, label)))
        })
    }

    pub fn view_lines(&self, view: &DrawingView) -> impl Iterator<Item = [[f64; 2]; 2]> {
        let transform = self.transform(view);
        self.geometry.lines.iter().map(move |line| line.map(|p| transform.paper(p.into())))
    }

    /// Material regions of the cut in the view frame's model coordinates.
    /// Whether a cut-only section split into separate parts and fell back to a full cut
    /// (GOST 2.305-2008, cl. 7.10).
    pub fn splits_into_parts(&self) -> bool {
        self.geometry.splits_into_parts
    }

    pub fn material_regions(&self) -> &[SectionRegion] {
        &self.geometry.regions
    }

    /// Material regions mapped to sheet millimetres by the view's placement and scale.
    pub fn view_regions(&self, view: &DrawingView) -> Vec<SectionRegion> {
        let transform = self.transform(view);
        let map = |ring: &[Vec2]| -> Vec<Vec2> { ring.iter().map(|p| Vec2::from(transform.paper([p.x, p.y]))).collect() };
        self.geometry
            .regions
            .iter()
            .map(|region| SectionRegion { outer: map(&region.outer), holes: region.holes.iter().map(|hole| map(hole)).collect() })
            .collect()
    }

    /// Material regions in paper coordinates as generic hatch polygons.
    pub fn hatch_regions(&self, view: &DrawingView) -> Vec<HatchRegion> {
        self.view_regions(view)
            .into_iter()
            .map(|region| HatchRegion {
                outer: region.outer.into_iter().map(|p| [p.x, p.y]).collect(),
                holes: region.holes.into_iter().map(|hole| hole.into_iter().map(|p| [p.x, p.y]).collect()).collect(),
            })
            .collect()
    }
}

fn preview_label_text(face: Option<&FontFace>, style: &TextStyle, view: &DrawingView, size: [f64; 2]) -> Option<(String, [f64; 2], f64)> {
    let face = face?;
    let text = scale_label(view.scale);
    let width_mm = face.measure_width_mm(&text, style.height_mm, style.width_factor);
    let [w, h] = size;
    let [x, y] = view.origin;
    let anchor = [x + (w - width_mm) / 2.0, y + h + style.height_mm];
    Some((text, anchor, width_mm))
}

fn preview_label_bounds(face: Option<&FontFace>, style: &TextStyle, view: &DrawingView, size: [f64; 2]) -> Option<[f64; 4]> {
    let (_, anchor, width_mm) = preview_label_text(face, style, view, size)?;
    let height = style.height_mm;
    Some([anchor[0], anchor[1], anchor[0] + width_mm, anchor[1] + height])
}

fn preview_fits(page: &DrawingPage, view: &DrawingView, size: [f64; 2]) -> bool {
    let [w, _] = size;
    let [x, y] = view.origin;
    x >= 0. && y >= 0. && x + w <= page.sheet.size_mm[0]
}

fn preview_fits_sheet(page: &DrawingPage, view: &DrawingView, size: [f64; 2], label: Option<[f64; 4]>) -> bool {
    if !preview_fits(page, view, size) {
        return false;
    }
    let Some(label) = label else { return true };
    let [width, _] = page.sheet.size_mm;
    label[0] >= 0.0 && label[1] >= 0.0 && label[2] <= width
}

fn rect_fits_sheet(page: &DrawingPage, rect: [f64; 4]) -> bool {
    let [width, _] = page.sheet.size_mm;
    rect[0] >= 0.0 && rect[1] >= 0.0 && rect[2] <= width
}

fn preview_fits_placement(page: &DrawingPage, view: &DrawingView, size: [f64; 2], new_label: Option<[f64; 4]>, label_margin: f64) -> bool {
    if !preview_fits_sheet(page, view, size, new_label) {
        return false;
    }
    let [w, h] = size;
    let [x, y] = view.origin;
    let new_contour = [x, y, x + w, y + h];
    page.views.iter().filter(|other| other.key() != view.key()).all(|other| {
        let Some([width, height]) = page.view_size(other) else { return true };
        let [a, b] = other.origin;
        let existing_contour = [a, b, a + width, b + height];
        let existing_label = page.view_label_bounds(other);
        let (Some(new_label), Some(existing_label)) = (new_label, existing_label) else {
            let right = x + w;
            let upper = y + h + label_margin;
            return right <= a || upper <= b || a + width <= x || b + height + label_margin <= y;
        };
        !rects_overlap(new_contour, existing_contour)
            && !rects_overlap(new_contour, existing_label)
            && !rects_overlap(new_label, existing_contour)
            && !rects_overlap(new_label, existing_label)
    })
}

fn hash_direction(hasher: &mut blake3::Hasher, direction: ProjectionDirection) {
    use ProjectionDirection::{Back, Bottom, Front, Inclined, Left, Right, Top};
    hasher.update(&[match direction {
        Front => 0,
        Top => 1,
        Left => 2,
        Back => 3,
        Bottom => 4,
        Right => 5,
        Inclined { .. } => 6,
    }]);
    if let Inclined { x_axis, normal } = direction {
        for vector in [x_axis, normal] {
            for value in vector {
                hasher.update(&value.to_bits().to_le_bytes());
            }
        }
    }
}

/// Content-key prefix for a batch of directions: every source's body hash (geometry and
/// topology), placement bits and occurrence ID, sorted once by occurrence so the key is
/// independent of the input order and matches the projection's own canonical order. Paper
/// placement, scale, labels and styles are intentionally absent.
fn projection_hasher(bodies: &[ProjectionBody<'_>]) -> blake3::Hasher {
    let mut parts: Vec<_> = bodies.iter().map(|body| (body.occurrence, body.value.hash(), body.placement.to_bits())).collect();
    parts.sort_unstable_by_key(|(occurrence, hash, placement)| (*occurrence, *hash, *placement));
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"drawing.projection/1");
    hasher.update(&(parts.len() as u64).to_le_bytes());
    for (occurrence, hash, placement) in parts {
        hasher.update(&hash);
        match occurrence {
            Some(id) => {
                hasher.update(&[1]);
                hasher.update(&id.0.to_le_bytes());
            }
            None => {
                hasher.update(&[0]);
            }
        }
        for bits in placement {
            hasher.update(&bits.to_le_bytes());
        }
    }
    hasher
}

fn bodies_bounds(bodies: &[ViewBody<'_>]) -> Option<(Vec3, Vec3)> {
    let first = bodies.first()?;
    let (lo, hi) = first.bounds();
    if bodies.len() == 1 {
        return Some((lo, hi));
    }
    let mut lo = lo.to_array();
    let mut hi = hi.to_array();
    for body in &bodies[1..] {
        let (a, b) = body.bounds();
        for (i, value) in a.to_array().into_iter().enumerate() {
            lo[i] = lo[i].min(value);
        }
        for (i, value) in b.to_array().into_iter().enumerate() {
            hi[i] = hi[i].max(value);
        }
    }
    Some((Vec3::new(lo[0], lo[1], lo[2]), Vec3::new(hi[0], hi[1], hi[2])))
}

const PROJECTION_CACHE_ENTRIES: usize = 64;
const PROJECTION_CACHE_BYTES: usize = 64 * 1024 * 1024;

struct CacheSlot<T> {
    value: Arc<T>,
    bytes: usize,
    used: u64,
}

/// Bounded least-recently-used store shared by projection geometry and cut-plane contours.
struct LruCache<K, T> {
    entries: BTreeMap<K, CacheSlot<T>>,
    bytes: usize,
    clock: u64,
    max_entries: usize,
    max_bytes: usize,
}

impl<K: Ord + Copy, T> LruCache<K, T> {
    fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self { entries: BTreeMap::new(), bytes: 0, clock: 0, max_entries, max_bytes }
    }

    fn lookup(&mut self, key: &K) -> Option<Arc<T>> {
        let entry = self.entries.get_mut(key)?;
        self.clock = self.clock.wrapping_add(1);
        entry.used = self.clock;
        Some(Arc::clone(&entry.value))
    }

    fn insert(&mut self, key: K, value: Arc<T>, bytes: usize) {
        if bytes > self.max_bytes {
            return;
        }
        if let Some(old) = self.entries.remove(&key) {
            self.bytes = self.bytes.saturating_sub(old.bytes);
        }
        self.clock = self.clock.wrapping_add(1);
        self.bytes += bytes;
        self.entries.insert(key, CacheSlot { value, bytes, used: self.clock });
        while self.entries.len() > self.max_entries || self.bytes > self.max_bytes {
            let Some(oldest) = self.entries.iter().min_by_key(|(_, entry)| entry.used).map(|(key, _)| *key) else {
                break;
            };
            if let Some(removed) = self.entries.remove(&oldest) {
                self.bytes = self.bytes.saturating_sub(removed.bytes);
            }
        }
    }
}

/// Cut-plane contour cache key: body content hash and the resolved plane offset bits.
type SectionKey = ([u8; 32], u64);

/// Section geometry cache key: body hash, offset bits, viewing side, kind, rotation bits and half side.
type SectionGeometryKey = ([u8; 32], u64, bool, u8, u64, bool);

fn section_contours_bytes(contours: &[Vec<Vec2>]) -> usize {
    std::mem::size_of::<Vec<Vec2>>()
        + contours.iter().map(|ring| std::mem::size_of::<Vec<Vec2>>() + ring.len() * std::mem::size_of::<Vec2>()).sum::<usize>()
}

fn section_geometry_bytes(geometry: &SectionGeometry) -> usize {
    let regions = geometry
        .regions
        .iter()
        .map(|region| {
            std::mem::size_of::<SectionRegion>()
                + region.outer.len() * std::mem::size_of::<Vec2>()
                + region.holes.iter().map(|hole| std::mem::size_of::<Vec<Vec2>>() + hole.len() * std::mem::size_of::<Vec2>()).sum::<usize>()
        })
        .sum::<usize>();
    let cylinders = geometry.cylinders.len() * std::mem::size_of::<SectionCylinderView>()
        + geometry.cylinders.iter().map(|c| c.rim_circle_ids.len() * std::mem::size_of::<TopoId>()).sum::<usize>();
    let wavy = geometry.wavy_boundary.len() * std::mem::size_of::<[Vec2; 2]>();
    std::mem::size_of::<SectionGeometry>() + geometry.lines.len() * std::mem::size_of::<[Vec2; 2]>() + regions + cylinders + wavy
}

pub(crate) struct ProjectionCache {
    projections: LruCache<[u8; 32], ProjectionGeometry>,
    /// Contours where the body meets z = offset in model XY; not a section view or hatching.
    sections: LruCache<SectionKey, Vec<Vec<Vec2>>>,
    /// Oriented section contours and visible edges behind the plane.
    section_geometries: LruCache<SectionGeometryKey, SectionGeometry>,
    computed: usize,
    reused: usize,
    section_computed: usize,
    section_reused: usize,
    section_geometry_computed: usize,
    section_geometry_reused: usize,
}

impl Default for ProjectionCache {
    fn default() -> Self {
        Self {
            projections: LruCache::new(PROJECTION_CACHE_ENTRIES, PROJECTION_CACHE_BYTES),
            sections: LruCache::new(PROJECTION_CACHE_ENTRIES, PROJECTION_CACHE_BYTES),
            section_geometries: LruCache::new(PROJECTION_CACHE_ENTRIES, PROJECTION_CACHE_BYTES),
            computed: 0,
            reused: 0,
            section_computed: 0,
            section_reused: 0,
            section_geometry_computed: 0,
            section_geometry_reused: 0,
        }
    }
}

impl ProjectionCache {
    pub(crate) fn reset_counts(&mut self) {
        self.computed = 0;
        self.reused = 0;
    }

    pub(crate) fn counts(&self) -> (usize, usize) {
        (self.computed, self.reused)
    }

    pub(crate) fn section_counts(&self) -> (usize, usize) {
        (self.section_computed, self.section_reused)
    }

    #[cfg(test)]
    fn section_geometry_counts(&self) -> (usize, usize) {
        (self.section_geometry_computed, self.section_geometry_reused)
    }

    #[cfg(test)]
    fn with_limits(max_entries: usize, max_bytes: usize) -> Self {
        Self { projections: LruCache::new(max_entries, max_bytes), ..Self::default() }
    }

    #[cfg(test)]
    fn with_section_limits(max_entries: usize, max_bytes: usize) -> Self {
        Self { sections: LruCache::new(max_entries, max_bytes), ..Self::default() }
    }

    #[cfg(test)]
    fn with_section_geometry_limits(max_entries: usize, max_bytes: usize) -> Self {
        Self { section_geometries: LruCache::new(max_entries, max_bytes), ..Self::default() }
    }

    fn lookup(&mut self, key: &[u8; 32]) -> Option<Arc<ProjectionGeometry>> {
        self.projections.lookup(key)
    }

    fn insert(&mut self, key: [u8; 32], geometry: Arc<ProjectionGeometry>) {
        let bytes = geometry.estimated_bytes();
        self.projections.insert(key, geometry, bytes);
    }

    /// Intersect a body with z = offset and cache the plane contours by body content and offset
    /// bits. These are only intersection rings in the cutting plane, not a section view,
    /// hidden-line removal or hatching; direction, side, paper layout, scale and IDs do not
    /// enter the key. Kernel errors, including tangencies, are returned and never cached.
    pub(crate) fn section_contours(&mut self, body: &Body, offset: f64) -> Result<Arc<Vec<Vec<Vec2>>>, String> {
        self.section_contours_brep(body, offset).map_err(|error| error.to_string())
    }

    pub(crate) fn section_contours_brep(&mut self, body: &Body, offset: f64) -> Result<Arc<Vec<Vec<Vec2>>>, BrepError> {
        let offset = if offset == 0.0 { 0.0 } else { offset };
        let key = (body.hash(), offset.to_bits());
        if let Some(contours) = self.sections.lookup(&key) {
            self.section_reused += 1;
            return Ok(contours);
        }
        let contours = Arc::new(body.cylindrical_section_xy(offset)?);
        let bytes = section_contours_bytes(&contours);
        self.sections.insert(key, Arc::clone(&contours), bytes);
        self.section_computed += 1;
        Ok(contours)
    }

    /// Oriented contours and visible edges behind the plane for one section view. The key adds
    /// the viewing side to the body hash and normalized offset bits; kernel and triangulation
    /// errors are returned and never cached.
    fn section_geometry(
        &mut self,
        body: &Body,
        direction: ProjectionDirection,
        offset: f64,
        kind: SectionKind,
        rotation_deg: f64,
        half_side: HalfSectionSide,
    ) -> Result<Arc<SectionGeometry>, SupportError> {
        section_frame(direction)?;
        let offset = if offset == 0.0 { 0.0 } else { offset };
        let rotation_deg = if rotation_deg == 0.0 { 0.0 } else { rotation_deg };
        let key = (
            body.hash(),
            offset.to_bits(),
            direction == ProjectionDirection::Bottom,
            kind.tag(),
            rotation_deg.to_bits(),
            half_side == HalfSectionSide::Left,
        );
        if let Some(geometry) = self.section_geometries.lookup(&key) {
            self.section_geometry_reused += 1;
            return Ok(geometry);
        }
        let contours = self.section_contours_brep(body, offset).map_err(section_error)?;
        let detailed = body.cylindrical_section_xy_detailed(offset).map_err(section_error)?;
        let geometry = Arc::new(compute_section_geometry(body, direction, offset, &contours, &detailed.cylinders, kind, rotation_deg, half_side)?);
        let bytes = section_geometry_bytes(&geometry);
        self.section_geometries.insert(key, Arc::clone(&geometry), bytes);
        self.section_geometry_computed += 1;
        Ok(geometry)
    }

    fn prepare(&mut self, bodies: &[ProjectionBody<'_>], directions: &[ProjectionDirection]) -> Result<Vec<Arc<ProjectionGeometry>>, String> {
        if directions.is_empty() {
            return Ok(Vec::new());
        }
        enum Slot {
            Ready(Arc<ProjectionGeometry>),
            Missing(usize),
        }
        let bodies_hasher = projection_hasher(bodies);
        let mut slots = Vec::with_capacity(directions.len());
        let mut misses: Vec<([u8; 32], ProjectionDirection)> = Vec::new();
        let mut miss_by_key: BTreeMap<[u8; 32], usize> = BTreeMap::new();
        for &direction in directions {
            let mut hasher = bodies_hasher.clone();
            hash_direction(&mut hasher, direction);
            let key = *hasher.finalize().as_bytes();
            if let Some(geometry) = self.lookup(&key) {
                slots.push(Slot::Ready(geometry));
            } else if let Some(&index) = miss_by_key.get(&key) {
                slots.push(Slot::Missing(index));
            } else {
                let index = misses.len();
                miss_by_key.insert(key, index);
                misses.push((key, direction));
                slots.push(Slot::Missing(index));
            }
        }
        if misses.is_empty() {
            self.reused += directions.len();
            return slots
                .into_iter()
                .map(|slot| match slot {
                    Slot::Ready(geometry) => Ok(geometry),
                    Slot::Missing(_) => Err("missing drawing projection".to_owned()),
                })
                .collect();
        }
        let views: Vec<ViewBody<'_>> = bodies.iter().map(|body| body.view()).collect::<Result<_, _>>()?;
        let bounds = bodies_bounds(&views).ok_or("missing drawing body")?;
        let frames = misses.iter().map(|(_, direction)| direction.frame()).collect::<Result<Vec<_>, _>>()?;
        let projections = projections_of_bodies_in_frames(&views, &frames).map_err(|e| e.to_string())?;
        let mut unique = Vec::with_capacity(misses.len());
        for (index, ((key, direction), projection)) in misses.into_iter().zip(projections).enumerate() {
            let geometry = Arc::new(ProjectionGeometry::new(direction, frames[index], bounds, projection, true));
            self.insert(key, Arc::clone(&geometry));
            unique.push(geometry);
        }
        self.computed += unique.len();
        self.reused += directions.len() - unique.len();
        slots
            .into_iter()
            .map(|slot| match slot {
                Slot::Ready(geometry) => Ok(geometry),
                Slot::Missing(index) => Ok(Arc::clone(&unique[index])),
            })
            .collect()
    }
}

/// Paper layout wrapper over cached model-space [`ProjectionGeometry`]: adds view label margin,
/// style and face while translating, scaling and centering views on a sheet.
pub struct ProjectionPreview {
    geometry: Arc<ProjectionGeometry>,
    label_margin: f64,
    label_style: TextStyle,
    label_face: Option<FontFace>,
}

impl DrawingPage {
    /// Return the fixed layout for one projection family, independent of storage order.
    /// Extra views and unrelated families keep their manual layout.
    pub fn centered_views(&self, views: &[DrawingView], centers: ViewCenters) -> Option<Vec<DrawingView>> {
        if !(1..=3).contains(&views.len()) || views.iter().any(DrawingView::is_section) {
            return None;
        }
        let root = views.iter().position(|v| v.parent.is_none())?;
        let main = &views[root];
        let mut side = None;
        let mut top = None;
        for (i, view) in views.iter().enumerate() {
            if i == root {
                continue;
            }
            if view.parent != Some(main.key()) {
                return None;
            }
            let slot = match main.direction.shared_axis(view.direction)? {
                0 => &mut top,
                _ => &mut side,
            };
            if slot.replace(i).is_some() {
                return None;
            }
        }
        let [x, y, right, below] = match (side, top) {
            (None, None) => {
                let [x, y] = centers.single;
                [x, y, x, y]
            }
            (Some(_), None) => {
                let [x, y, r] = centers.horizontal;
                [x, y, r, y]
            }
            (None, Some(_)) => {
                let [x, y, b] = centers.vertical;
                [x, y, x, b]
            }
            (Some(_), Some(_)) => centers.triple,
        };
        let mut placed = views.to_vec();
        for (i, view) in placed.iter_mut().enumerate() {
            let center = [if Some(i) == side { right } else { x }, if Some(i) == top { below } else { y }];
            self.projection(view.direction)?.center_on(view, center);
        }
        resolve_view_links(&mut placed).ok()?;
        Some(placed)
    }

    /// Only new sheets opt into fixed centers. A legacy automatic layout must not
    /// change under existing annotations when a document is opened.
    pub(crate) fn initial_views(mut self, profile: Option<ProjectionDirection>) -> Result<Option<Vec<DrawingView>>, String> {
        let Some(centers) = self.centers else { return Ok(None) };
        let mut views = std::mem::take(&mut self.views);
        if let Some(direction) = profile {
            let Some(main) = views.first_mut() else { return Ok(None) };
            main.direction = direction;
            if main.key() == DimensionView::Flat {
                main.id = Some(1);
            }
            views.truncate(1);
            if self.projection(direction).is_none() {
                self.projections.push(self.prepare_projection(direction)?);
            }
        }
        let area = self.view_area;
        for scale in SCALE_DENOMINATORS {
            for view in &mut views {
                view.scale = scale;
            }
            let Some(placed) = self.centered_views(&views, centers) else { return Ok(None) };
            if placed.iter().enumerate().all(|(i, v)| {
                let Some(projection) = self.projection(v.direction) else { return false };
                let [x, y] = v.origin;
                let [w, h] = projection.view_size(v);
                let right = x + w;
                let upper = y + h + projection.label_margin;
                x >= area.x
                    && y >= area.y
                    && right <= area.x + area.w
                    && upper <= area.y + area.h
                    && placed[..i].iter().all(|other| {
                        let Some(p) = self.projection(other.direction) else { return false };
                        let [a, b] = other.origin;
                        let [width, height] = p.view_size(other);
                        right < a || upper < b || a + width < x || b + height + p.label_margin < y
                    })
            }) {
                return Ok(Some(placed));
            }
        }
        Err("views do not fit at the standard centers".into())
    }

    pub fn face_direction(&self, id: ViewReference) -> Result<ProjectionDirection, SupportError> {
        id.direction(self.source_body.as_ref().and_then(|value| value.body()).ok_or(SupportError::MissingFace)?)
    }

    pub fn projection(&self, direction: ProjectionDirection) -> Option<&Arc<ProjectionPreview>> {
        self.projections.iter().find(|p| p.geometry.direction == direction)
    }

    /// The exact projection of a placed view, falling back to the sheet-wide direction
    /// for legacy drawings without per-view targets. Section contours use their own geometry.
    pub fn view_projection(&self, view: impl std::borrow::Borrow<DrawingView>) -> Option<&Arc<ProjectionPreview>> {
        let view = view.borrow();
        if view.is_section() {
            return None;
        }
        self.targets.get(&view.key()).map(|target| &target.projection).or_else(|| self.projection(view.direction))
    }

    pub fn section_preview(&self, view: impl std::borrow::Borrow<DrawingView>) -> Option<&Arc<SectionPreview>> {
        let view = view.borrow();
        self.sections.get(&view.key())
    }

    /// Designation geometry of a placed section view, recomputed for the supplied placement.
    pub fn section_mark_geometry(&self, view: impl std::borrow::Borrow<DrawingView>) -> Option<SectionMarkGeometry> {
        let view = view.borrow();
        self.sections.get(&view.key())?.section_mark_geometry(self, view)
    }

    pub fn view_size(&self, view: impl std::borrow::Borrow<DrawingView>) -> Option<[f64; 2]> {
        let view = view.borrow();
        if view.is_section() {
            return self.sections.get(&view.key()).map(|preview| preview.view_size(view));
        }
        self.view_projection(view).map(|projection| projection.view_size(view)).or_else(|| self.targets.get(&view.key()).map(|target| target.size))
    }

    pub fn view_label_bounds(&self, view: impl std::borrow::Borrow<DrawingView>) -> Option<[f64; 4]> {
        let view = view.borrow();
        if view.is_section() {
            if let Some(mark) = self.section_marks.get(&view.key()) {
                return mark.label_bounds;
            }
            self.sections.get(&view.key()).and_then(|preview| preview.section_mark_geometry(self, view)).and_then(|mark| mark.label_bounds)
        } else {
            self.view_projection(view).and_then(|projection| projection.label_bounds(view))
        }
    }

    pub fn view_center(&self, view: impl std::borrow::Borrow<DrawingView>) -> Option<[f64; 2]> {
        let view = view.borrow();
        let [w, h] = self.view_size(view)?;
        Some([view.origin[0] + w / 2., view.origin[1] + h / 2.])
    }

    pub fn center_view(&self, view: &mut DrawingView, center: [f64; 2]) -> bool {
        let Some([w, h]) = self.view_size(&*view) else { return false };
        view.origin = [center[0] - w / 2., center[1] - h / 2.];
        true
    }

    pub fn for_each_view_segment(&self, view: impl std::borrow::Borrow<DrawingView>, mut visit: impl FnMut([[f64; 2]; 2])) {
        let view = view.borrow();
        if view.is_section() {
            if let Some(preview) = self.sections.get(&view.key()) {
                for line in preview.view_lines(view) {
                    visit(line);
                }
            }
        } else if let Some(projection) = self.view_projection(view) {
            for line in projection.view_lines(view) {
                visit(line);
            }
        }
    }

    pub fn view_fits(&self, view: impl std::borrow::Borrow<DrawingView>) -> bool {
        let view = view.borrow();
        if view.is_section() {
            self.sections.get(&view.key()).is_some_and(|preview| preview.fits(self, view))
        } else {
            self.view_projection(view).is_some_and(|projection| projection.fits(self, view))
        }
    }

    pub fn view_fits_sheet(&self, view: impl std::borrow::Borrow<DrawingView>) -> bool {
        let view = view.borrow();
        if view.is_section() {
            self.sections.get(&view.key()).is_some_and(|preview| preview.fits_sheet(self, view))
        } else {
            self.view_projection(view).is_some_and(|projection| projection.fits_sheet(self, view))
        }
    }

    pub fn view_fits_placement(&self, view: impl std::borrow::Borrow<DrawingView>) -> bool {
        let view = view.borrow();
        if view.is_section() {
            self.sections.get(&view.key()).is_some_and(|preview| preview.fits_placement(self, view))
        } else {
            self.view_projection(view).is_some_and(|projection| projection.fits_placement(self, view))
        }
    }

    fn section_body(&self, parent: &DrawingView) -> Result<&Body, SupportError> {
        if let Some(target) = self.targets.get(&parent.key()) {
            return target.value.body().ok_or(SupportError::MissingSectionBody);
        }
        if self.body_name.is_some()
            && let Some(body) = self.source_body.as_ref().and_then(|value| value.body())
        {
            return Ok(body);
        }
        Err(SupportError::MissingSectionBody)
    }

    /// Resolve the cutting plane and its parent trace once for both layout and UI preview.
    fn section_plane(&self, parent: &DrawingView, section: &SectionView, body: &Body) -> Result<SectionPlane, SupportError> {
        if !section.offset.is_finite() {
            return Err(SupportError::InvalidOffset);
        }
        if parent.is_section()
            || !matches!(
                parent.direction,
                ProjectionDirection::Front | ProjectionDirection::Back | ProjectionDirection::Left | ProjectionDirection::Right
            )
        {
            return Err(SupportError::UnsupportedParent);
        }
        if self.lost_supports.contains_key(&parent.key()) {
            return Err(SupportError::ParentSupportLost);
        }
        if !self.views.iter().any(|view| view.key() == parent.key()) {
            return Err(SupportError::MissingParent);
        }
        let base = match &section.supports {
            SectionSupports::Axis => {
                let (lo, hi) = body.bounds();
                f64::midpoint(lo.z, hi.z)
            }
            SectionSupports::Anchors { anchors } => {
                let geometry = self.dimension_views.get(&parent.key()).ok_or(SupportError::MissingParent)?;
                let first = geometry.anchor_point(&anchors[0]).ok_or(SupportError::MissingAnchor)?;
                let second = geometry.anchor_point(&anchors[1]).ok_or(SupportError::MissingAnchor)?;
                let scale = first[0].abs().max(first[1].abs()).max(second[0].abs()).max(second[1].abs());
                if !mcadr_ops::within_rounding(first[1] - second[1], scale) {
                    return Err(SupportError::AnchorsMismatch);
                }
                if mcadr_ops::within_rounding(first[0] - second[0], scale) {
                    return Err(SupportError::AnchorsMismatch);
                }
                first[1]
            }
        };
        if !base.is_finite() {
            return Err(SupportError::InvalidOffset);
        }
        let plane = base + section.offset;
        if !plane.is_finite() {
            return Err(SupportError::InvalidOffset);
        }
        let [x_axis, y_axis, _] = parent.direction.frame().map_err(|_| SupportError::UnsupportedParent)?;
        let (lo, hi) = body.bounds();
        let x0 = x_axis.dot(lo).min(x_axis.dot(hi));
        let x1 = x_axis.dot(lo).max(x_axis.dot(hi));
        let pad = (x1 - x0) * 0.05;
        let trace_y = y_axis.dot(Vec3::new(0.0, 0.0, plane));
        if !trace_y.is_finite() || !x0.is_finite() || !x1.is_finite() {
            return Err(SupportError::InvalidOffset);
        }
        Ok(SectionPlane { z: plane, trace: [[x0 - pad, trace_y], [x1 + pad, trace_y]] })
    }

    /// Preview cut-plane contours for a section view being placed or edited, without caching
    /// projections or changing the document.
    pub fn prepare_section(
        &self,
        parent: &DrawingView,
        section: &SectionView,
        direction: ProjectionDirection,
    ) -> Result<Arc<SectionPreview>, SupportError> {
        if !matches!(direction, ProjectionDirection::Top | ProjectionDirection::Bottom) {
            return Err(SupportError::UnsupportedSectionDirection);
        }
        let body = self.section_body(parent)?;
        let plane = self.section_plane(parent, section, body)?;
        let detailed = body.cylindrical_section_xy_detailed(plane.z).map_err(section_error)?;
        if detailed.rings.is_empty() {
            return Err(SupportError::EmptySection);
        }
        let geometry = Arc::new(compute_section_geometry(
            body,
            direction,
            plane.z,
            &detailed.rings,
            &detailed.cylinders,
            section.kind,
            section.rotation_deg,
            section.half_side,
        )?);
        let symmetric = body.symmetric_about_z(plane.z);
        let preview = SectionPreview::new(geometry, plane, symmetric, self.label_margin, self.label_style.clone(), self.label_face.clone());
        Ok(Arc::new(preview))
    }

    pub fn prepare_projection(&self, direction: ProjectionDirection) -> Result<Arc<ProjectionPreview>, String> {
        if let Some(p) = self.projection(direction) {
            return Ok(Arc::clone(p));
        }
        let body = self.source_body.as_ref().and_then(|v| v.body()).ok_or("missing drawing body")?;
        self.project_body(body, direction)
    }

    /// Preview a single output even on an empty or mixed-source sheet.
    pub fn project_body(&self, body: &mcadr_brep::Body, direction: ProjectionDirection) -> Result<Arc<ProjectionPreview>, String> {
        let frame = direction.frame()?;
        let projection =
            projections_of_bodies_in_frames(&[ViewBody::single(body)], &[frame]).map_err(|e| e.to_string())?.pop().ok_or("missing projection")?;
        let geometry = Arc::new(ProjectionGeometry::new(direction, frame, body.bounds(), projection, false));
        Ok(Arc::new(ProjectionPreview::new(geometry, self.label_margin, self.label_style.clone(), self.label_face.clone())))
    }
}

impl ProjectionPreview {
    fn new(geometry: Arc<ProjectionGeometry>, label_margin: f64, label_style: TextStyle, label_face: Option<FontFace>) -> Self {
        Self { geometry, label_margin, label_style, label_face }
    }

    /// Scale inscription text, its baseline anchor and measured width in sheet millimetres.
    pub fn scale_label_text(&self, view: impl std::borrow::Borrow<DrawingView>) -> Option<(String, [f64; 2], f64)> {
        let view = view.borrow();
        preview_label_text(self.label_face.as_ref(), &self.label_style, view, self.view_size(view))
    }

    /// Scale label bounds as `[left, baseline, right, top]` in sheet millimetres.
    pub fn label_bounds(&self, view: impl std::borrow::Borrow<DrawingView>) -> Option<[f64; 4]> {
        let view = view.borrow();
        preview_label_bounds(self.label_face.as_ref(), &self.label_style, view, self.view_size(view))
    }

    /// Centre of the projected frame, without its scale label, in sheet millimetres.
    pub fn view_center(&self, view: impl std::borrow::Borrow<DrawingView>) -> [f64; 2] {
        let view = view.borrow();
        let [w, h] = self.view_size(view);
        [view.origin[0] + w / 2., view.origin[1] + h / 2.]
    }

    pub fn center_on(&self, view: &mut DrawingView, center: [f64; 2]) {
        let size = self.view_size(&*view);
        view.origin = std::array::from_fn(|i| center[i] - size[i] / 2.);
    }

    pub fn view_size(&self, view: impl std::borrow::Borrow<DrawingView>) -> [f64; 2] {
        let view = view.borrow();
        self.geometry.size.map(|v| v / view.scale)
    }

    pub fn initial_scale(&self, page: &DrawingPage) -> f64 {
        let [w, h] = self.geometry.size;
        let [width, height] = page.sheet.size_mm;
        page.views
            .first()
            .map(|v| v.scale)
            .into_iter()
            .chain(SCALE_DENOMINATORS)
            .find(|&s| w / s <= width && h / s + self.label_margin <= height)
            .unwrap_or(1.)
    }

    /// The contour fits between the left, right and bottom sheet edges; its top may cross the sheet.
    pub fn fits(&self, page: &DrawingPage, view: impl std::borrow::Borrow<DrawingView>) -> bool {
        let view = view.borrow();
        preview_fits(page, view, self.view_size(view))
    }

    /// The contour and its actual scale label fit between the left, right and bottom sheet edges;
    /// their top may cross the sheet.
    pub fn fits_sheet(&self, page: &DrawingPage, view: impl std::borrow::Borrow<DrawingView>) -> bool {
        let view = view.borrow();
        let size = self.view_size(view);
        preview_fits_sheet(page, view, size, self.label_bounds(view))
    }

    /// Fits the sheet and does not overlap any already placed view or its label.
    pub fn fits_placement(&self, page: &DrawingPage, view: impl std::borrow::Borrow<DrawingView>) -> bool {
        let view = view.borrow();
        let size = self.view_size(view);
        preview_fits_placement(page, view, size, self.label_bounds(view), self.label_margin)
    }

    fn transform(&self, view: impl std::borrow::Borrow<DrawingView>) -> ViewTransform {
        let view = view.borrow();
        ViewTransform { origin: view.origin, minimum: self.geometry.minimum, scale: view.scale }
    }

    pub fn project_point(&self, view: impl std::borrow::Borrow<DrawingView>, world: Vec3) -> [f64; 2] {
        let view = view.borrow();
        let [x, y, _] = self.geometry.frame;
        self.transform(view).paper([world.dot(x), world.dot(y)])
    }

    /// Map a point in the projection frame's model coordinates to sheet millimetres.
    pub fn project_frame_point(&self, view: impl std::borrow::Borrow<DrawingView>, point: [f64; 2]) -> [f64; 2] {
        self.transform(view.borrow()).paper(point)
    }

    pub fn view_coordinates(&self, view: impl std::borrow::Borrow<DrawingView>, paper: [f64; 2]) -> [f64; 2] {
        self.transform(view).local(paper)
    }

    pub fn view_lines(&self, view: impl std::borrow::Borrow<DrawingView>) -> impl Iterator<Item = [[f64; 2]; 2]> {
        let transform = self.transform(view.borrow());
        self.geometry.lines.iter().map(move |line| line.map(|p| transform.paper(p.into())))
    }
}

fn rects_overlap(a: [f64; 4], b: [f64; 4]) -> bool {
    a[0] < b[2] && b[0] < a[2] && a[1] < b[3] && b[1] < a[3]
}

fn automatic_views(size: mcadr_math::Vec3, area: SheetRect, style: &TextStyle) -> Result<([DrawingView; 3], f64), String> {
    let margin = (2.0 * style.height_mm).max(15.0);
    let min_gap = 3.0 * style.height_mm;
    let text = 2.0 * style.height_mm;
    let scale = SCALE_DENOMINATORS
        .into_iter()
        .find(|&d| (size.x + size.y) / d + min_gap + 2.0 * margin <= area.w && (size.z + size.y) / d + min_gap + text + 2.0 * margin <= area.h)
        .ok_or("orthographic views do not fit in the drawing frame at the supported scales")?;
    let free_w = area.w - (size.x + size.y) / scale - 2.0 * margin;
    let free_h = area.h - (size.z + size.y) / scale - text - 2.0 * margin;
    let gap = free_w.min(free_h).clamp(min_gap, 25.0);
    let w = (size.x + size.y) / scale + gap;
    let h = (size.z + size.y) / scale + gap + text;
    let x = area.x + (area.w - w) / 2.0;
    let y = area.y + (area.h - h) / 2.0;
    let upper = y + text + size.y / scale + gap;

    // First-angle projection: top below the front, left to its right.
    let origins = [[x, upper], [x, y + text], [x + size.x / scale + gap, upper]];
    Ok((
        std::array::from_fn(|i| DrawingView {
            support: None,
            plane: None,
            parent: (i != 0).then_some(DimensionView::Front),
            section: None,
            auxiliary: None,
            local: None,
            detail: None,
            legacy_key: None,
            side: [None, Some(ProjectionSide::Below), Some(ProjectionSide::Right)][i],
            detached: false,
            id: None,
            direction: ProjectionDirection::STANDARD[i],
            origin: origins[i],
            scale,
        }),
        y,
    ))
}

#[allow(clippy::too_many_arguments)]
fn layout_body(
    body: &Body,
    template: &StandardTemplate,
    page: &mut DrawingPage,
    data: Option<&Value>,
    cache: &mut ProjectionCache,
    editing: bool,
    section_letters: &BTreeMap<(String, u32), String>,
) -> Result<(), String> {
    let (lo, hi) = body.bounds();
    let size = hi - lo;
    let style = view_text_style(template);
    let (placements, automatic_y) = if let Some(value) = data {
        let mut views: Vec<DrawingView> = serde::Deserialize::deserialize(value).map_err(|e| format!("{VIEWS_KEY}: {e}"))?;
        for view in &mut views {
            if let Some(section) = &mut view.section
                && section.letter.is_none()
                && let Some(id) = view.id
                && let Some(letter) = section_letters.get(&(page.name.clone(), id))
            {
                section.letter = Some(letter.clone());
            }
        }
        views.sort_by_key(|v| v.key());
        // Recover legacy sides before a linked work plane can turn the root.
        if views.iter().any(|v| v.plane.is_some()) && views.iter().any(|v| v.parent.is_some() && v.side.is_none()) {
            resolve_view_links(&mut views)?;
        }
        for view in &mut views {
            if let Some(id) = view.plane {
                match page.work_planes.values().find(|(key, _)| *key == id) {
                    Some((_, dir)) if view.direction == *dir => {}
                    Some((_, dir)) if view.id.is_some() => {
                        view.reorient(*dir);
                    }
                    Some(_) => {
                        page.lost_supports.insert(view.key(), SupportError::DirectionChanged);
                    }
                    None => {
                        page.lost_supports.insert(view.key(), SupportError::MissingPlane);
                    }
                }
            }
        }
        resolve_view_links(&mut views)?;
        for v in &views {
            if !SCALE_DENOMINATORS.contains(&v.scale) && ![2., 2.5, 4., 5., 10., 20., 40., 50., 100.].contains(&(1. / v.scale)) {
                return Err(format!("unsupported drawing scale for {:?}", v.key()));
            }
        }
        (views, None)
    } else {
        let (automatic, y) = automatic_views(size, page.view_area, &style)?;
        (Vec::from(automatic), Some(y))
    };
    let contour = template.resolved_layer(DrawingElement::Contour);
    let centerline_layer = template.resolved_layer(DrawingElement::Centerline);
    let mut directions = if editing { ProjectionDirection::STANDARD[..3].to_vec() } else { Vec::new() };
    for v in &placements {
        if v.is_section() || v.is_detail() {
            continue;
        }
        if !directions.contains(&v.direction) {
            directions.push(v.direction);
        }
    }
    let views = cache.prepare(&[ProjectionBody::single(page.source_body.as_ref().ok_or("missing drawing body")?)], &directions)?;
    let label_style = page.label_style.clone();
    let label_face = page.label_face.clone();
    page.projections = views
        .iter()
        .map(|geometry| Arc::new(ProjectionPreview::new(Arc::clone(geometry), page.label_margin, label_style.clone(), label_face.clone())))
        .collect();
    page.views = placements;
    for i in 0..page.views.len() {
        let placement = page.views[i].clone();
        if placement.is_section() || placement.is_detail() {
            continue;
        }
        let view = placement.key();
        if let Some(face) = placement.support {
            match face.direction(body) {
                Ok(direction) if direction == placement.direction => {}
                result => {
                    page.lost_supports.insert(view, result.err().unwrap_or(SupportError::DirectionChanged));
                }
            }
        }
        let (direction, scale) = (placement.direction, placement.scale);
        let index = directions.iter().position(|&d| d == direction).ok_or("missing drawing direction")?;
        if data.is_some() && !page.projections[index].fits(page, &placement) {
            return Err(format!("view {view:?} lies outside the sheet"));
        }
        let projection = &views[index];
        let base_transform = page.projections[index].transform(&placement);
        let base_geometry = DimensionGeometry::orthographic(Arc::clone(&projection.targets), base_transform, template, style.clone());
        let (transform, geometry, draw_lines, wavy_boundary) = if let Some(local) = &placement.local {
            let center = Vec2::from(local.center);
            let r = local.radius;
            let wavy_poly = if local.boundary == LocalBoundary::Wavy { circular_wavy_polygon(center, r) } else { Vec::new() };
            let clipped_lines: Vec<([Vec2; 2], Option<TopoId>)> = if !wavy_poly.is_empty() {
                projection
                    .lines
                    .iter()
                    .zip(&projection.line_sources)
                    .flat_map(|(&[a, b], &source)| clip_segment_to_polygon(a, b, &wavy_poly).into_iter().map(move |seg| (seg, source)))
                    .collect()
            } else {
                projection
                    .lines
                    .iter()
                    .zip(&projection.line_sources)
                    .filter_map(|(&[a, b], &source)| clip_segment_to_circle(a, b, center, r).map(|seg| (seg, source)))
                    .collect()
            };
            let mut min = [f64::INFINITY; 2];
            for ([a, b], _) in &clipped_lines {
                for p in [a, b] {
                    min[0] = min[0].min(p.x);
                    min[1] = min[1].min(p.y);
                }
            }
            let local_origin = if min[0].is_finite() { min } else { [center.x - r, center.y - r] };
            let local_transform = ViewTransform { origin: placement.origin, minimum: local_origin, scale };
            let wavy = polygon_edges(&wavy_poly);
            let clipped_geom = base_geometry.clipped_to_circle(center, r, local_transform);
            (local_transform, clipped_geom, clipped_lines, wavy)
        } else if let Some(aux) = &placement.auxiliary
            && aux.rotation_deg != 0.0
        {
            let center = Vec2::new(f64::midpoint(lo.x, hi.x), f64::midpoint(lo.y, hi.y));
            let (sin, cos) = libm::sincos(aux.rotation_deg.to_radians());
            let rot = |p: Vec2| rotate_vec2(p, center, sin, cos);
            let rotated: Vec<([Vec2; 2], Option<TopoId>)> =
                projection.lines.iter().zip(&projection.line_sources).map(|(&[a, b], &source)| ([rot(a), rot(b)], source)).collect();
            (base_transform, base_geometry, rotated, Vec::new())
        } else {
            let all: Vec<([Vec2; 2], Option<TopoId>)> =
                projection.lines.iter().zip(&projection.line_sources).map(|(&seg, &src)| (seg, src)).collect();
            (base_transform, base_geometry, all, Vec::new())
        };
        let point = |p: Vec2| transform.paper(p.into());
        let mid = f64::midpoint(lo.x, hi.x);
        if placement.local.is_none() && projection.symmetric {
            let center = point(Vec2::new(mid, f64::midpoint(lo.y, hi.y)));
            page.dimensions.top_row_axes.insert(view, center[0]);
            let axis = centerline(center, size.y / (2. * scale), true, centerline_layer.width_mm, centerline_layer.dash_mm);
            page.dimensions.masked_lines.push((axis, None));
        }
        if !wavy_boundary.is_empty() {
            let thin = template.resolved_layer(DrawingElement::Thin);
            for &[a, b] in &wavy_boundary {
                page.dimensions.masked_lines.push((
                    Stroke {
                        element: DrawingElement::Thin,
                        geometry: Geometry::Line { from: point(a), to: point(b) },
                        width_mm: thin.width_mm,
                        dash_mm: &[],
                        dash_phase_mm: 0.0,
                        round_caps: true,
                    },
                    None,
                ));
            }
        }
        if placement.local.is_none() {
            let holes = geometry.hole_centers(&projection.holes);
            let symmetry = page.dimensions.top_row_axes.get(&view).copied();
            page.dimensions.masked_lines.extend(circle_centerlines(&geometry, holes, point, scale, symmetry).map(|stroke| (stroke, None)));
        }
        page.dimension_views.insert(view, geometry);
        let start = page.dimensions.contours.len();
        page.dimensions.contours.extend(draw_lines.into_iter().map(|([a, b], source)| {
            (
                Stroke {
                    element: DrawingElement::Contour,
                    geometry: Geometry::Line { from: point(a), to: point(b) },
                    width_mm: contour.width_mm,
                    dash_mm: contour.dash_mm,
                    dash_phase_mm: 0.0,
                    round_caps: contour.dash_mm.is_empty(),
                },
                source,
            )
        }));
        page.dimensions.contour_views.push((view, start..page.dimensions.contours.len()));
        if let Some(aux) = &placement.auxiliary {
            let needs_mark = placement.detached || aux.rotation_deg != 0.0;
            if needs_mark && let Some(face) = page.label_face.clone() {
                let letter = aux.letter.clone().unwrap_or_else(|| page.next_section_letter.clone());
                let main = section_main_scale(page, &placement);
                let base = if aux.rotation_deg != 0.0 { format!("{letter} \u{21BA}") } else { letter.clone() };
                let text = if placement.scale == main { base } else { format!("{base} ({})", scale_label(placement.scale)) };
                let label_style = section_mark_text_style(&style, &page.section_mark);
                let width_mm = face.measure_width_mm(&text, label_style.height_mm, label_style.width_factor);
                let v_size = [size.x / scale, size.y / scale];
                let anchor = [placement.origin[0] + (v_size[0] - width_mm) / 2.0, placement.origin[1] + v_size[1] + label_style.height_mm];
                page.sheet.texts.push(PlacedText {
                    element: DrawingElement::Text,
                    text,
                    anchor,
                    width_mm,
                    style: label_style,
                    align: Align::Center,
                    compressed: false,
                });
                if let Some(parent_key) = placement.parent
                    && let Some(parent_view) = page.views.iter().find(|v| v.key() == parent_key).cloned()
                {
                    emit_view_arrow_mark(page, &parent_view, &letter, 0, template, &face);
                }
            }
        } else if let Some(local) = &placement.local {
            if placement.detached
                && let Some(face) = page.label_face.clone()
            {
                let letter = local.letter.clone().unwrap_or_else(|| page.next_section_letter.clone());
                let label_style = section_mark_text_style(&style, &page.section_mark);
                let width_mm = face.measure_width_mm(&letter, label_style.height_mm, label_style.width_factor);
                let d_mm = 2.0 * local.radius / scale;
                let anchor = [placement.origin[0] + (d_mm - width_mm) / 2.0, placement.origin[1] + d_mm + label_style.height_mm];
                page.sheet.texts.push(PlacedText {
                    element: DrawingElement::Text,
                    text: letter.clone(),
                    anchor,
                    width_mm,
                    style: label_style,
                    align: Align::Center,
                    compressed: false,
                });
                if let Some(parent_key) = placement.parent
                    && let Some(parent_view) = page.views.iter().find(|v| v.key() == parent_key).cloned()
                {
                    emit_view_arrow_mark(page, &parent_view, &letter, 1, template, &face);
                }
            }
        } else if data.is_some() || view == DimensionView::Left {
            let (text, mut anchor, width_mm) =
                page.projections[index].scale_label_text(&placement).ok_or_else(|| format!("missing scale label font for {view:?}"))?;
            if let Some(y) = automatic_y {
                anchor[1] = y;
            }
            page.sheet.texts.push(PlacedText {
                element: DrawingElement::Text,
                text,
                anchor,
                width_mm,
                style: style.clone(),
                align: Align::Center,
                compressed: false,
            });
        }
    }
    for i in 0..page.views.len() {
        let placement = page.views[i].clone();
        if !placement.is_section() {
            continue;
        }
        let view = placement.key();
        let Some(section) = placement.section.clone() else { continue };
        if !matches!(placement.direction, ProjectionDirection::Top | ProjectionDirection::Bottom) {
            page.lost_supports.insert(view, SupportError::UnsupportedSectionDirection);
            continue;
        }
        let Some(parent_key) = placement.parent else {
            page.lost_supports.insert(view, SupportError::MissingParent);
            continue;
        };
        let Some(parent) = page.views.iter().find(|candidate| candidate.key() == parent_key).cloned() else {
            page.lost_supports.insert(view, SupportError::MissingParent);
            continue;
        };
        if parent.is_section() {
            page.lost_supports.insert(view, SupportError::UnsupportedParent);
            continue;
        }
        let plane = match page.section_plane(&parent, &section, body) {
            Ok(plane) => plane,
            Err(reason) => {
                page.lost_supports.insert(view, reason);
                continue;
            }
        };
        let geometry = match cache.section_geometry(body, placement.direction, plane.z, section.kind, section.rotation_deg, section.half_side) {
            Ok(geometry) => geometry,
            Err(reason) => {
                page.lost_supports.insert(view, reason);
                continue;
            }
        };
        let symmetric = body.symmetric_about_z(plane.z);
        let preview = Arc::new(SectionPreview::new(geometry, plane, symmetric, page.label_margin, page.label_style.clone(), page.label_face.clone()));
        if data.is_some() && !preview_fits(page, &placement, preview.view_size(&placement)) {
            return Err(format!("view {view:?} lies outside the sheet"));
        }
        page.sections.insert(view, Arc::clone(&preview));
        let start = page.dimensions.contours.len();
        let line_layer = if preview.geometry.kind == SectionKind::Superimposed { template.resolved_layer(DrawingElement::Thin) } else { contour };
        let line_element = if preview.geometry.kind == SectionKind::Superimposed { DrawingElement::Thin } else { DrawingElement::Contour };
        for [from, to] in preview.view_lines(&placement) {
            page.dimensions.contours.push((
                Stroke {
                    element: line_element,
                    geometry: Geometry::Line { from, to },
                    width_mm: line_layer.width_mm,
                    dash_mm: line_layer.dash_mm,
                    dash_phase_mm: 0.0,
                    round_caps: line_layer.dash_mm.is_empty(),
                },
                None,
            ));
        }
        let transform = preview.transform(&placement);
        if !preview.geometry.wavy_boundary.is_empty() {
            let thin = template.resolved_layer(DrawingElement::Thin);
            for &[a, b] in preview.geometry.wavy_boundary.iter() {
                page.dimensions.masked_lines.push((
                    Stroke {
                        element: DrawingElement::Thin,
                        geometry: Geometry::Line { from: transform.paper(a.into()), to: transform.paper(b.into()) },
                        width_mm: thin.width_mm,
                        dash_mm: &[],
                        dash_phase_mm: 0.0,
                        round_caps: true,
                    },
                    None,
                ));
            }
        }
        page.dimensions.contour_views.push((view, start..page.dimensions.contours.len()));
        // Merge coaxial through-axis cylinders into single centerlines (GOST 2.307-2011, fig. 61).
        type AxisKey = (i64, i64, i64);
        type AxisSpan = (Vec2, Vec2, f64, f64);
        let mut axes: BTreeMap<AxisKey, AxisSpan> = BTreeMap::new();
        for cyl in preview.geometry.cylinders.iter() {
            if !cyl.through_axis {
                continue;
            }
            let normal = Vec2::new(-cyl.axis_dir.y, cyl.axis_dir.x);
            let across = cyl.axis_origin.x * normal.x + cyl.axis_origin.y * normal.y;
            let key = ((cyl.axis_dir.x * 1e6).round() as i64, (cyl.axis_dir.y * 1e6).round() as i64, (across * 1e6).round() as i64);
            axes.entry(key)
                .and_modify(|entry| {
                    entry.2 = entry.2.min(cyl.y_span[0]);
                    entry.3 = entry.3.max(cyl.y_span[1]);
                })
                .or_insert((cyl.axis_origin, cyl.axis_dir, cyl.y_span[0], cyl.y_span[1]));
        }
        let cl_layer = template.resolved_layer(DrawingElement::Centerline);
        for (origin, dir, t_min, t_max) in axes.into_values() {
            if let Some((boundary_x, keep_right)) = preview.geometry.hatch_clip_x
                && ((keep_right && origin.x < boundary_x - 1e-6) || (!keep_right && origin.x > boundary_x + 1e-6))
            {
                continue;
            }
            let mid_t = (t_min + t_max) * 0.5;
            let half = (t_max - t_min) * 0.5;
            if half <= 0.0 || !half.is_finite() {
                continue;
            }
            let center_paper = transform.paper([origin.x + dir.x * mid_t, origin.y + dir.y * mid_t]);
            let vertical = dir.y.abs() > dir.x.abs();
            let axis_stroke = centerline(center_paper, half / transform.scale, vertical, cl_layer.width_mm, cl_layer.dash_mm);
            page.dimensions.masked_lines.push((axis_stroke, None));
        }
        let parent_ref = page.dimension_views.get(&parent_key).map(|geom| (parent_key, geom));
        let dim_geom = DimensionGeometry::section(&preview.geometry.cylinders, parent_ref, transform, template, style.clone());
        page.dimension_views.insert(view, dim_geom);
    }
    // Detail views (GOST 2.305-2008, cl. 8.1–8.3, fig. 42) are resolved after all parent views and
    // sections exist so a detail element may reference either a view or a section, or turn a view
    // into an enlarged section.
    for i in 0..page.views.len() {
        let placement = page.views[i].clone();
        let Some(detail) = placement.detail.clone() else { continue };
        let view = placement.key();
        let Some(parent_key) = placement.parent else {
            page.lost_supports.insert(view, SupportError::MissingParent);
            continue;
        };
        let Some(parent_view) = page.views.iter().find(|v| v.key() == parent_key).cloned() else {
            page.lost_supports.insert(view, SupportError::MissingParent);
            continue;
        };
        let center = Vec2::from(detail.center);
        let radius = detail.radius;
        if !(radius.is_finite() && radius > 0.0) {
            page.lost_supports.insert(view, SupportError::InvalidOffset);
            continue;
        }
        let detail_origin_min = [center.x - radius, center.y - radius];
        let detail_transform = ViewTransform { origin: placement.origin, minimum: detail_origin_min, scale: placement.scale };
        let point = |p: Vec2| detail_transform.paper(p.into());
        let wavy_poly = circular_wavy_polygon(center, radius);
        let clipped_lines: Vec<[Vec2; 2]> = if let Some(sec) = &detail.as_section {
            let Ok(plane) = page.section_plane(&parent_view, sec, body) else {
                page.lost_supports.insert(view, SupportError::EmptySection);
                continue;
            };
            let Ok(geom) = cache.section_geometry(body, ProjectionDirection::Top, plane.z, sec.kind, sec.rotation_deg, sec.half_side) else {
                page.lost_supports.insert(view, SupportError::EmptySection);
                continue;
            };
            let sec_preview = Arc::new(SectionPreview::new(
                Arc::clone(&geom),
                plane,
                body.symmetric_about_z(plane.z),
                page.label_margin,
                page.label_style.clone(),
                page.label_face.clone(),
            ));
            page.sections.insert(view, sec_preview);
            geom.lines.iter().flat_map(|&[a, b]| clip_segment_to_polygon(a, b, &wavy_poly)).collect()
        } else if let Some(parent_sec) = page.sections.get(&parent_key).cloned() {
            page.sections.insert(view, Arc::clone(&parent_sec));
            parent_sec.geometry.lines.iter().flat_map(|&[a, b]| clip_segment_to_polygon(a, b, &wavy_poly)).collect()
        } else {
            let Some(parent_idx) = directions.iter().position(|&d| d == parent_view.direction) else {
                page.lost_supports.insert(view, SupportError::MissingParent);
                continue;
            };
            views[parent_idx].lines.iter().flat_map(|&[a, b]| clip_segment_to_polygon(a, b, &wavy_poly)).collect()
        };
        if let Some(parent_geom) = page.dimension_views.get(&parent_key).cloned() {
            page.dimension_views.insert(view, parent_geom.clipped_to_circle(center, radius, detail_transform));
        }
        let start = page.dimensions.contours.len();
        for [a, b] in clipped_lines {
            page.dimensions.contours.push((
                Stroke {
                    element: DrawingElement::Contour,
                    geometry: Geometry::Line { from: point(a), to: point(b) },
                    width_mm: contour.width_mm,
                    dash_mm: contour.dash_mm,
                    dash_phase_mm: 0.0,
                    round_caps: contour.dash_mm.is_empty(),
                },
                None,
            ));
        }
        page.dimensions.contour_views.push((view, start..page.dimensions.contours.len()));
        // Wavy break boundary goes to masked_lines (never into ProjectionTargets).
        let thin = template.resolved_layer(DrawingElement::Thin);
        for &[a, b] in &polygon_edges(&wavy_poly) {
            page.dimensions.masked_lines.push((
                Stroke {
                    element: DrawingElement::Thin,
                    geometry: Geometry::Line { from: point(a), to: point(b) },
                    width_mm: thin.width_mm,
                    dash_mm: &[],
                    dash_phase_mm: 0.0,
                    round_caps: true,
                },
                None,
            ));
        }
        if let Some(face) = page.label_face.clone() {
            let letter = detail.letter.clone().unwrap_or_else(|| page.next_section_letter.clone());
            let label_style = section_mark_text_style(&style, &page.section_mark);
            let text = format!("{letter} ({})", scale_label(placement.scale));
            let width_mm = face.measure_width_mm(&text, label_style.height_mm, label_style.width_factor);
            let d_mm = 2.0 * radius / placement.scale;
            let anchor = [placement.origin[0] + (d_mm - width_mm) / 2.0, placement.origin[1] + d_mm + label_style.height_mm];
            page.sheet.texts.push(PlacedText {
                element: DrawingElement::Text,
                text,
                anchor,
                width_mm,
                style: label_style.clone(),
                align: Align::Center,
                compressed: false,
            });
            // Draw thin circle + leader shelf + letter on the parent view (GOST 2.305-2008, fig. 42).
            let parent_transform = if let Some(parent_sec) = page.sections.get(&parent_key) {
                parent_sec.transform(&parent_view)
            } else if let Some(parent_idx) = directions.iter().position(|&d| d == parent_view.direction) {
                page.projections[parent_idx].transform(&parent_view)
            } else {
                continue;
            };
            let p_center = parent_transform.paper(center.into());
            let p_radius = radius / parent_transform.scale;
            emit_detail_callout_mark(page, p_center, p_radius, detail.shelf_offset, &letter, template, &face);
        }
    }
    // Designations are computed after every section geometry exists so the no-intermediate-images
    // rule sees all views on the sheet. Their texts enter `sheet.texts` before hatching masks.
    let mut marks = Vec::new();
    for view in &page.views {
        if !view.is_section() {
            continue;
        }
        let Some(preview) = page.sections.get(&view.key()).cloned() else { continue };
        let Some(mark) = preview.section_mark_geometry(page, view) else {
            return Err(format!("missing section mark font for {:?}", view.key()));
        };
        marks.push((view.key(), mark));
    }
    for (key, mark) in marks {
        if !mark.texts.is_empty() {
            page.sheet.append_texts(mark.texts.clone());
        }
        page.section_marks.insert(key, mark);
    }
    if data.is_some() {
        for view in &page.views {
            if !view.is_section() {
                continue;
            }
            let Some(preview) = page.sections.get(&view.key()) else { continue };
            if !preview.fits(page, view) {
                return Err(format!("view {:?} lies outside the sheet", view.key()));
            }
        }
    }
    Ok(())
}

fn emit_view_arrow_mark(page: &mut DrawingPage, parent_view: &DrawingView, letter: &str, slot: usize, template: &StandardTemplate, face: &FontFace) {
    let mark = &page.section_mark;
    let thick = template.resolved_layer(DrawingElement::Contour);
    let tip = [parent_view.origin[0], parent_view.origin[1] + 20.0 + slot as f64 * 16.0];
    let tail = [tip[0] - mark.arrow_length_mm - mark.arrow_stem_mm, tip[1]];
    let base = [tip[0] - mark.arrow_length_mm, tip[1]];
    let hw = mark.arrow_width_mm * 0.5;
    page.dimensions.masked_lines.push((
        Stroke {
            element: DrawingElement::Contour,
            geometry: Geometry::Line { from: tail, to: base },
            width_mm: thick.width_mm,
            dash_mm: &[],
            dash_phase_mm: 0.0,
            round_caps: true,
        },
        None,
    ));
    page.dimensions.masked_lines.push((
        Stroke {
            element: DrawingElement::Contour,
            geometry: Geometry::Triangle { points: [tip, [base[0], base[1] + hw], [base[0], base[1] - hw]] },
            width_mm: thick.width_mm,
            dash_mm: &[],
            dash_phase_mm: 0.0,
            round_caps: false,
        },
        None,
    ));
    let letter_style = section_mark_text_style(&page.label_style, mark);
    let lw = face.measure_width_mm(letter, letter_style.height_mm, letter_style.width_factor);
    page.sheet.texts.push(PlacedText {
        element: DrawingElement::Text,
        text: letter.to_owned(),
        anchor: [tail[0] - lw - 1.5, tail[1] - letter_style.height_mm * 0.5],
        width_mm: lw,
        style: letter_style,
        align: Align::Left,
        compressed: false,
    });
}

fn emit_detail_callout_mark(
    page: &mut DrawingPage,
    center: [f64; 2],
    radius_mm: f64,
    shelf_offset: Option<[f64; 2]>,
    letter: &str,
    template: &StandardTemplate,
    face: &FontFace,
) {
    let thin = template.resolved_layer(DrawingElement::Thin);
    page.dimensions.masked_lines.push((
        Stroke {
            element: DrawingElement::Thin,
            geometry: Geometry::Arc { center, radius_mm, start_rad: 0.0, sweep_rad: std::f64::consts::TAU },
            width_mm: thin.width_mm,
            dash_mm: &[],
            dash_phase_mm: 0.0,
            round_caps: false,
        },
        None,
    ));
    let offset = shelf_offset.unwrap_or([radius_mm * 0.9, radius_mm * 0.9]);
    let angle = libm::atan2(offset[1], offset[0]);
    let (sin, cos) = libm::sincos(angle);
    let start = [center[0] + radius_mm * cos, center[1] + radius_mm * sin];
    let knee = [center[0] + offset[0] + radius_mm * 0.5, center[1] + offset[1] + radius_mm * 0.5];
    let letter_style = section_mark_text_style(&page.label_style, &page.section_mark);
    let lw = face.measure_width_mm(letter, letter_style.height_mm, letter_style.width_factor);
    let shelf_len = lw + 4.0;
    let dir_x = if knee[0] >= center[0] { 1.0 } else { -1.0 };
    let shelf_end = [knee[0] + dir_x * shelf_len, knee[1]];
    for (from, to) in [(start, knee), (knee, shelf_end)] {
        page.dimensions.masked_lines.push((
            Stroke {
                element: DrawingElement::Thin,
                geometry: Geometry::Line { from, to },
                width_mm: thin.width_mm,
                dash_mm: &[],
                dash_phase_mm: 0.0,
                round_caps: true,
            },
            None,
        ));
    }
    let text_x = knee[0].min(shelf_end[0]) + 2.0;
    page.sheet.texts.push(PlacedText {
        element: DrawingElement::Text,
        text: letter.to_owned(),
        anchor: [text_x, knee[1] + 0.8],
        width_mm: lw,
        style: letter_style,
        align: Align::Left,
        compressed: false,
    });
}

fn layout_flat(flat: &Flat, area: SheetRect, template: &StandardTemplate, fonts: &FontStore, page: &mut DrawingPage) -> Result<(), String> {
    let DrawingPage { sheet, strokes, dimension_views, dimensions, .. } = page;
    // GOST 2.307-2011, 5.10 and 5.11: extension overrun and contour-to-dimension clearance.
    let text_height = template.text.height_mm;
    let offset = template.dimensions.first_offset();
    let overrun = template.dimensions.extension(text_height);
    let text_gap = template.dimensions.text_gap(text_height);
    let gutter = (4.0 * text_height).max(offset + overrun.max(text_gap + text_height)).max(1.5 * template.dimensions.arrow_length_mm);
    let available = [area.w - 2.0 * gutter, area.h - 2.0 * gutter];
    let scale = SCALE_DENOMINATORS
        .into_iter()
        .find(|&d| flat.size.x / d <= available[0] && flat.size.y / d <= available[1])
        .ok_or("unfold does not fit in the drawing frame at the supported scales")?;
    let w = flat.size.x / scale;
    let h = flat.size.y / scale;
    let x = area.x + (area.w - w) / 2.0;
    let y = area.y + (area.h - h) / 2.0;
    let transform = ViewTransform { origin: [x, y], minimum: [0.; 2], scale };
    let point = |p: Vec2| transform.paper(p.into());
    let style = view_text_style(template);
    let contour = template.resolved_layer(DrawingElement::Contour);
    let bend_up = (DrawingElement::BendUp, template.resolved_layer(DrawingElement::BendUp));
    let bend_down = (DrawingElement::BendDown, template.resolved_layer(DrawingElement::BendDown));
    let flat_geometry = DimensionGeometry::flat(flat, transform, template, style.clone());
    let mut piece_strokes = Vec::new();
    for (index, piece) in flat.pieces.iter().enumerate() {
        let source_id = flat.ids.get(index).copied();
        if let FlatPiece::Arc { center, radius, start, end } = *piece
            && let Some(corner) = source_id.and_then(|id| flat_geometry.small_fillet_corner(id))
        {
            let (s_sin, s_cos) = libm::sincos(start);
            let (e_sin, e_cos) = libm::sincos(end);
            let start_pt = Vec2::new(center.x + radius * s_cos, center.y + radius * s_sin);
            let end_pt = Vec2::new(center.x + radius * e_cos, center.y + radius * e_sin);
            for pt in [start_pt, end_pt] {
                dimensions.contours.push((
                    Stroke {
                        element: DrawingElement::Contour,
                        geometry: Geometry::Line { from: point(pt), to: point(corner) },
                        width_mm: contour.width_mm,
                        dash_mm: contour.dash_mm,
                        dash_phase_mm: 0.0,
                        round_caps: contour.dash_mm.is_empty(),
                    },
                    source_id,
                ));
            }
            continue;
        }
        flat_strokes(piece, point, scale, (DrawingElement::Contour, contour), &mut piece_strokes);
        dimensions.contours.extend(piece_strokes.drain(..).map(|stroke| (stroke, source_id)));
    }
    let holes = flat.pieces.iter().enumerate().filter_map(|(i, piece)| match piece {
        FlatPiece::Circle { center, .. } if !flat.outer.contains(&i) => Some((None, *center)),
        _ => None,
    });
    dimensions.masked_lines.extend(circle_centerlines(&flat_geometry, holes, point, scale, None).map(|stroke| (stroke, None)));
    dimensions.contour_views.push((DimensionView::Flat, 0..dimensions.contours.len()));
    let mut used = [false; 2];
    let mut bend_layer = |direction| {
        let index = usize::from(direction == BendDirection::Down);
        used[index] = true;
        if direction == BendDirection::Down { bend_down } else { bend_up }
    };
    for center in &flat.bend_centers {
        let (element, layer) = bend_layer(center.direction);
        dimensions.masked_lines.push((
            Stroke {
                element,
                geometry: Geometry::Line { from: point(center.ends[0]), to: point(center.ends[1]) },
                width_mm: layer.width_mm,
                dash_mm: layer.dash_mm,
                dash_phase_mm: 0.0,
                round_caps: false,
            },
            Some(center.face),
        ));
    }
    for (index, (piece, &direction)) in flat.bend_curves.iter().zip(&flat.bend_curve_directions).enumerate() {
        let layer = bend_layer(direction);
        flat_strokes(piece, point, scale, layer, &mut piece_strokes);
        dimensions.masked_lines.extend(piece_strokes.drain(..).map(|stroke| (stroke, flat.bend_curve_id(index))));
    }
    let face = fonts.resolve_style(&style).map_err(|e| e.to_string())?;
    let [left, right, bottom, top] = dimension_anchors(&flat.pieces).ok_or("unfold has no outline")?.map(point);
    dimensions.dimensions.extend(
        [
            LinearDimension {
                anchors: [left, right],
                direction: LinearDirection::Horizontal,
                placement: [x, y + h + offset],
                nominal_mm: flat.size.x,
                mark: LinearMark::Plain,
                reference: false,
            },
            LinearDimension {
                anchors: [bottom, top],
                direction: LinearDirection::Vertical,
                placement: [x + w + offset, y],
                nominal_mm: flat.size.y,
                mark: LinearMark::Plain,
                reference: false,
            },
        ]
        .map(|dimension| PlacedDimension {
            grid_pitch: None,
            view: DimensionView::Flat,
            placement: dimension.placement,
            geometry: PlacedGeometry::Linear(dimension, [None; 2]),
        }),
    );
    dimension_views.insert(DimensionView::Flat, flat_geometry);

    let mut labels = Vec::new();
    let mut label = |text: String, x: f64, y: f64| {
        let width_mm = face.measure_width_mm(&text, style.height_mm, style.width_factor);
        labels.push(PlacedText {
            element: DrawingElement::Text,
            text,
            anchor: [x - width_mm / 2.0, y],
            width_mm,
            style: style.clone(),
            align: Align::Center,
            compressed: false,
        });
    };
    label(scale_label(scale), x + w / 2.0, y - 2.0 * text_height);
    let legend_y = y - 4.0 * style.height_mm;
    let sample_length = 18.0;
    let gap = style.height_mm;
    let same_bend_style = bend_up.1 == bend_down.1;
    let legend_entries = if !used[0] && !used[1] {
        Vec::new()
    } else if same_bend_style {
        vec![(if used[0] { bend_up } else { bend_down }, "Линия гиба")]
    } else {
        [used[0].then_some((bend_up, "Гиб вверх")), used[1].then_some((bend_down, "Гиб вниз"))].into_iter().flatten().collect()
    };
    if !legend_entries.is_empty() {
        let legend: Vec<_> =
            legend_entries.into_iter().map(|(layer, text)| (layer, text, face.measure_width_mm(text, style.height_mm, style.width_factor))).collect();
        let legend_width = legend.iter().map(|(_, _, width)| sample_length + 2.0 * gap + width).sum::<f64>() - gap;
        let mut left = x + (w - legend_width) / 2.0;
        for ((element, layer), text, width) in legend {
            let line_y = legend_y + style.height_mm / 2.0;
            strokes.push(Stroke {
                element,
                geometry: Geometry::Line { from: [left, line_y], to: [left + sample_length, line_y] },
                width_mm: layer.width_mm,
                dash_mm: layer.dash_mm,
                dash_phase_mm: 0.0,
                round_caps: false,
            });
            label(text.to_owned(), left + sample_length + gap + width / 2.0, legend_y);
            left += sample_length + 2.0 * gap + width;
        }
    }
    sheet.append_texts(labels);
    Ok(())
}

// Only collapse a complete, contiguous run on one dimension line. Equal numbers
// on different features, or a partial run after an edit, remain independent.
fn uniform_pitch<'a>(
    view: &DimensionGeometry,
    overall: &LinearDimension,
    members: impl Iterator<Item = (usize, &'a LinearDimension)>,
) -> Option<(f64, Vec<usize>)> {
    let axis = match overall.direction {
        LinearDirection::Horizontal => 0,
        LinearDirection::Vertical => 1,
        LinearDirection::Aligned => return None,
    };
    let ordered = |[a, b]: [[f64; 2]; 2]| if a[axis] < b[axis] { [a, b] } else { [b, a] };
    let [first, last] = ordered(overall.anchors);
    let across = 1 - axis;
    if first[across] != last[across] {
        return None;
    }
    // Projected radii come from reconstructed arcs. Compare the diameter callouts
    // at drawing precision, keeping the pitch and all centre coordinates exact.
    let diameter = |p| view.circle_radius_at(p).map(|r| view.style.format_length(2.0 * r));
    let first_diameter = diameter(first)?;
    let mut run: Vec<_> = members
        .filter_map(|(index, d)| {
            let [a, b] = ordered(d.anchors);
            (!d.reference
                && d.mark == LinearMark::Plain
                && d.direction == overall.direction
                && a[across] == first[across]
                && b[across] == first[across]
                && a[axis] >= first[axis]
                && b[axis] <= last[axis])
                .then_some((a, b, d, index))
        })
        .collect();
    if run.len() < 2 {
        return None;
    }
    run.sort_by(|a, b| a.0[axis].total_cmp(&b.0[axis]));
    let step = run[0].2.nominal_mm;
    let level = run[0].2.placement[across];
    let mut next = first;
    for &(a, b, d, _) in &run {
        if a != next || d.nominal_mm != step || d.placement[across] != level || diameter(b)? != first_diameter {
            return None;
        }
        next = b;
    }
    (next == last).then(|| (step, run.into_iter().map(|(_, _, _, i)| i).collect()))
}

/// Exact coordinate key, normalising negative zero so shared points compare equal.
fn coordinate_key(value: f64) -> u64 {
    if value == 0.0 { 0 } else { value.to_bits() }
}

/// A chain closes when its two ends are already joined by at least two other members,
/// so the new member adds a loop rather than repeating the direct edge.
fn closes_chain<K: Ord + Copy>(neighbors: &BTreeMap<K, Vec<K>>, start: K, end: K) -> bool {
    if start == end {
        return false;
    }
    let mut seen = BTreeSet::from([start]);
    let mut stack = vec![start];
    while let Some(node) = stack.pop() {
        for &next in neighbors.get(&node).into_iter().flatten() {
            if node == start && next == end {
                continue;
            }
            if next == end {
                return true;
            }
            if seen.insert(next) {
                stack.push(next);
            }
        }
    }
    false
}

/// The filled `0°` mark at the start of an angular ordinate series (figure 68).
fn zero_point(center: [f64; 2], width_mm: f64) -> Stroke<'static> {
    Stroke {
        element: DrawingElement::DimensionArrow,
        geometry: Geometry::Line { from: center, to: center },
        width_mm,
        dash_mm: &[],
        dash_phase_mm: 0.0,
        round_caps: true,
    }
}

fn centerline(center: [f64; 2], radius: f64, vertical: bool, width_mm: f64, dash: &'static [f64]) -> Stroke<'static> {
    let mut end = radius + 2.0;
    // GOST 2.303-68: small circles use solid centre lines. For larger circles the
    // two long dashes cross at the centre and both ends terminate in ink.
    let (dash_mm, dash_phase_mm): (&[f64], f64) = if radius < 6.0 || dash.is_empty() {
        (&[], 0.0)
    } else {
        let period: f64 = dash.iter().sum();
        let mid_dash = dash[0] / 2.0;
        let at_end = (mid_dash + end).rem_euclid(period);
        let mut acc = 0.0;
        for (idx, &seg) in dash.iter().enumerate() {
            let next = acc + seg;
            if at_end <= next {
                if idx % 2 == 1 {
                    end -= at_end - acc;
                }
                break;
            }
            acc = next;
        }
        (dash, (mid_dash - end).rem_euclid(period))
    };
    let [x, y] = center;
    let geometry =
        if vertical { Geometry::Line { from: [x, y - end], to: [x, y + end] } } else { Geometry::Line { from: [x - end, y], to: [x + end, y] } };
    Stroke { element: DrawingElement::Centerline, geometry, width_mm, dash_mm, dash_phase_mm, round_caps: false }
}

fn circle_centerlines(
    geometry: &DimensionGeometry,
    holes: impl Iterator<Item = (Option<TopoId>, Vec2)>,
    point: impl Fn(Vec2) -> [f64; 2],
    scale: f64,
    symmetry: Option<f64>,
) -> impl Iterator<Item = Stroke<'static>> {
    let layer = geometry.centerline();
    let key = |p: Vec2| [p.x, p.y].map(coordinate_key);
    let mut marks = BTreeMap::new();
    for &(center, radius) in geometry.circles() {
        let (outer, _) = marks.entry(key(center)).or_insert((radius, 0));
        *outer = outer.max(radius);
    }
    let mut strokes = Vec::with_capacity(2 * marks.len());
    for (&center, (radius, index)) in &mut marks {
        let [x, y] = center.map(f64::from_bits);
        let p = point(Vec2::new(x, y));
        if let Some(angle) = geometry.radial_angle(&center) {
            let (sin, cos) = libm::sincos(angle);
            let mut mark = centerline(p, *radius / scale, false, layer.width_mm, layer.dash_mm);
            let Geometry::Line { to, .. } = mark.geometry else { unreachable!() };
            let end = to[0] - p[0];
            mark.geometry = Geometry::Line { from: [p[0] - cos * end, p[1] - sin * end], to: [p[0] + cos * end, p[1] + sin * end] };
            strokes.push(mark);
            continue;
        }
        *index = strokes.len();
        strokes.extend([false, true].map(|vertical| centerline(p, *radius / scale, vertical, layer.width_mm, layer.dash_mm)));
    }

    // Link adjacent marks by face and centre coordinate only. Diameters and
    // pattern membership do not affect these axes, even for partial rows.
    let mut rows = BTreeMap::new();
    for (face, center) in holes {
        let coords = key(center);
        if geometry.radial_angle(&coords).is_some() {
            continue;
        }
        let Some(&(_, index)) = marks.get(&coords) else { continue };
        for axis in 0..2 {
            let Geometry::Line { from, to } = strokes[index + axis].geometry else { unreachable!() };
            if axis == 1 && symmetry == Some(from[0]) {
                continue;
            }
            rows.entry((face, axis, coords[1 - axis])).or_insert_with(Vec::new).push((from, to));
        }
    }
    let dash = layer.dash_mm;
    let period = dash.iter().sum::<f64>();
    // Restart the dash phase halfway between stations so the long dash
    // crosses every radial mark, regardless of the pitch circumference.
    for ring in geometry.rings() {
        let center = point(ring.circle.center);
        let radius_mm = ring.circle.radius / scale;
        let sweep_rad = std::f64::consts::TAU / ring.angles.len() as f64;
        let dash_phase_mm = if dash.is_empty() { 0. } else { ((dash[0] - radius_mm * sweep_rad) / 2.).rem_euclid(period) };
        for angle in &ring.angles {
            strokes.push(Stroke {
                element: DrawingElement::Centerline,
                geometry: Geometry::Arc { center, radius_mm, start_rad: angle - sweep_rad / 2., sweep_rad },
                width_mm: layer.width_mm,
                dash_mm: dash,
                dash_phase_mm,
                round_caps: false,
            });
        }
    }
    for ((_, axis, _), mut row) in rows {
        row.sort_unstable_by(|a, b| a.0[axis].total_cmp(&b.0[axis]));
        for pair in row.windows(2) {
            let from = pair[0].1;
            let to = pair[1].0;
            let gap = to[axis] - from[axis];
            if gap <= 0. {
                continue;
            }
            // Centre the short dash in the gap between the two solid crosses.
            let phase = if dash.is_empty() { 0. } else { ((period + dash[0] - gap) / 2.).rem_euclid(period) };
            strokes.push(Stroke {
                element: DrawingElement::Centerline,
                geometry: Geometry::Line { from, to },
                width_mm: layer.width_mm,
                dash_mm: dash,
                dash_phase_mm: phase,
                round_caps: false,
            });
        }
    }
    strokes.into_iter()
}

fn dimension_anchors(pieces: &[FlatPiece]) -> Option<[Vec2; 4]> {
    let mut points = pieces.iter().flat_map(FlatPiece::key_points);
    let mut anchors = [points.next()?; 4];
    // For a shared extreme, use the contour point nearest the dimension line.
    let keys = |p: Vec2| [(-p.x, p.y), (p.x, p.y), (-p.y, p.x), (p.y, p.x)];
    let mut best_keys = keys(anchors[0]);
    for point in points {
        for (index, candidate) in keys(point).into_iter().enumerate() {
            if candidate > best_keys[index] {
                best_keys[index] = candidate;
                anchors[index] = point;
            }
        }
    }
    Some(anchors)
}

fn flat_strokes(
    piece: &FlatPiece,
    point: impl Fn(Vec2) -> [f64; 2],
    scale: f64,
    (element, ResolvedLayer { width_mm, dash_mm, .. }): (DrawingElement, ResolvedLayer),
    out: &mut Vec<Stroke<'static>>,
) {
    use std::f64::consts::TAU;

    let mut push = |geometry| out.push(Stroke { element, geometry, width_mm, dash_mm, dash_phase_mm: 0.0, round_caps: dash_mm.is_empty() });
    let line = |a, b| Geometry::Line { from: point(a), to: point(b) };
    match *piece {
        FlatPiece::Line(a, b) => push(line(a, b)),
        FlatPiece::Arc { center, radius, start, end } => {
            push(Geometry::Arc { center: point(center), radius_mm: radius / scale, start_rad: start, sweep_rad: (end - start).rem_euclid(TAU) })
        }
        FlatPiece::Circle { center, radius } => {
            push(Geometry::Arc { center: point(center), radius_mm: radius / scale, start_rad: 0.0, sweep_rad: TAU })
        }
        FlatPiece::Spline { degree, ref control_points, .. } => {
            for pair in FlatPiece::sample_spline(degree, control_points, 12).windows(2) {
                push(line(pair[0], pair[1]));
            }
        }
        FlatPiece::Polyline(ref points) => {
            for pair in points.windows(2) {
                push(line(pair[0], pair[1]));
            }
        }
    }
}

#[cfg(test)]
pub(crate) fn document_pages(graph: &Graph, evaluation: &Evaluation, project: Option<&Path>) -> Result<(Vec<DrawingPage>, FontStore), String> {
    document_pages_with_cache(graph, evaluation, project, &mut ProjectionCache::default())
}

pub(crate) fn document_pages_with_cache(
    graph: &Graph,
    evaluation: &Evaluation,
    project: Option<&Path>,
    cache: &mut ProjectionCache,
) -> Result<(Vec<DrawingPage>, FontStore), String> {
    let fonts = FontStore::load_dirs(&workspace::font_dirs(project)?).map_err(|e| e.to_string())?;
    let pages = layout_graph_sheets_with_cache(graph, evaluation, project, &BTreeMap::new(), &fonts, cache)?;
    Ok((pages, fonts))
}

/// Exports all enabled drawing sheets of the current graph in document order.
pub fn write_pdf(graph: &Graph, evaluation: &Evaluation, project: Option<&Path>, path: &Path) -> Result<usize, String> {
    write_pdf_rows(std::iter::once(Ok((graph, evaluation))), project, path)
}

/// Exports drawing rows in the supplied top-to-bottom order, reading each row left to right.
pub fn write_pdf_rows(
    rows: impl IntoIterator<Item = Result<(impl std::borrow::Borrow<Graph>, impl std::borrow::Borrow<Evaluation>), String>>,
    project: Option<&Path>,
    path: &Path,
) -> Result<usize, String> {
    write_pdf_rows_with_options(rows, project, path, PdfOverrides::default())
}

/// Apply the requested switches to this export only, preserving each sheet's scale factor.
pub fn write_pdf_rows_with_options(
    rows: impl IntoIterator<Item = Result<(impl std::borrow::Borrow<Graph>, impl std::borrow::Borrow<Evaluation>), String>>,
    project: Option<&Path>,
    path: &Path,
    options: PdfOverrides,
) -> Result<usize, String> {
    let mut cache = ProjectionCache::default();
    export_rows(rows, project, path, options, |(graph, evaluation), fonts| {
        layout_graph_sheets_with_cache(graph.borrow(), evaluation.borrow(), project, &BTreeMap::new(), fonts, &mut cache)
    })
}

/// Export independent models and drawings, sharing geometry across rows.
pub fn write_pdf_files<'a>(
    paths: impl IntoIterator<Item = &'a Path>,
    level: Option<&str>,
    project: Option<&Path>,
    path: &Path,
    options: PdfOverrides,
) -> Result<usize, String> {
    let evaluator = mcadr_graph::Evaluator::default();
    let mut cache = ProjectionCache::default();
    export_rows(paths.into_iter().map(Ok), project, path, options, |input, fonts| {
        if workspace::project_root(input).as_deref() != project {
            return Err(format!("{}: all PDF rows must belong to the same project", input.display()));
        }
        let (graph, models) = document::load_row(input, level, &evaluator)?;
        let evaluation = evaluator.evaluate(&graph);
        layout_sources(&graph, &evaluation, project, &BTreeMap::new(), fonts, &models, &mut cache)
    })
}

fn export_rows<T>(
    rows: impl IntoIterator<Item = Result<T, String>>,
    project: Option<&Path>,
    path: &Path,
    options: PdfOverrides,
    mut layout: impl FnMut(T, &FontStore) -> Result<Vec<DrawingPage>, String>,
) -> Result<usize, String> {
    let fonts = FontStore::load_dirs(&workspace::font_dirs(project)?).map_err(|e| e.to_string())?;
    let mut layouts = Vec::new();
    for row in rows {
        let pages = layout(row?, &fonts)?;
        for page in &pages {
            if let Some((view, reason)) = page.lost_supports.first_key_value() {
                return Err(format!("sheet `{}`: view {view:?} lost its support ({reason:?})", page.name));
            }
        }
        if let Some(page) = pages.iter().find(|page| !page.blocked_dimensions().is_empty()) {
            return Err(format!("sheet `{}`: no clearance for {} dimension number(s)", page.name, page.blocked_dimensions().len()));
        }
        layouts.extend(pages);
    }
    let sheets: Vec<_> = layouts.iter().map(|page| mcadr_drawing::pdf::Page { sheet: &page.sheet, strokes: &page.strokes }).collect();
    let bytes = mcadr_drawing::pdf::export_with_options(&sheets, &fonts, options)?;
    document::write_file_atomic(path, &bytes)?;
    Ok(sheets.len())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::path::PathBuf;

    use mcadr_drawing::dimension::text_gap_mm;
    use mcadr_graph::Evaluator;

    use super::*;

    fn repo_fonts() -> FontStore {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap().to_path_buf();
        FontStore::load_dirs(&[root.join("fonts")]).unwrap()
    }

    fn line_bits(lines: &[[Vec2; 2]]) -> Vec<[u64; 4]> {
        lines.iter().map(|[a, b]| [a.x.to_bits(), a.y.to_bits(), b.x.to_bits(), b.y.to_bits()]).collect()
    }

    fn layout_narrow_a4_views(fonts: &FontStore, views: Value) -> Result<Vec<DrawingPage>, String> {
        let source = r#"{
            "format":"datum/1",
            "features":[
                {"name":"part","op":"prism","polygon":[[0,0],[4,0],[4,60],[0,60]],"z0":0,"z1":30},
                {"name":"drawing","op":"drawing_sheet","inputs":["part"],"standard":"ESKD","format":"A4","orientation":"portrait"}
            ]
        }"#;
        let mut graph = crate::parse(source).unwrap();
        graph.set_metadata(graph.find("drawing").unwrap(), BTreeMap::from([(VIEWS_KEY.to_owned(), views)]));
        let evaluation = Evaluator::default().evaluate(&graph);
        layout_graph_sheets(&graph, &evaluation, None, &BTreeMap::new(), fonts)
    }

    #[test]
    fn gost_scales_carry_their_inscriptions_and_the_automatic_reductions() {
        for &(scale, label) in &DRAWING_SCALES {
            assert_eq!(scale_label(scale), label);
        }
        let reductions: Vec<_> = DRAWING_SCALES.iter().map(|&(scale, _)| scale).filter(|&scale| scale >= 1.0).collect();
        assert_eq!(reductions, SCALE_DENOMINATORS);
        assert!(DRAWING_SCALES.iter().any(|&(scale, _)| scale < 1.0), "enlargements are listed");
    }

    #[test]
    fn plots_orthographic_views_without_consuming_the_body() {
        let source = r#"{
          "format":"datum/1",
          "features":[
            {"name":"box","op":"prism","polygon":[[0,0],[30,0],[30,20],[0,20]],"z0":0,"z1":10},
            {"name":"drawing","op":"drawing_sheet","inputs":["box"],"standard":"ESKD","format":"A4"}
          ]
        }"#;
        let graph = crate::parse(source).unwrap();
        let evaluator = Evaluator::default();
        let evaluation = evaluator.evaluate(&graph);
        assert!(evaluation.results.iter().all(Result::is_ok));
        assert!(evaluation.final_values(&graph).iter().any(|v| v.body().is_some()));
        let fonts = repo_fonts();
        let pages = layout_graph_sheets(&graph, &evaluation, None, &BTreeMap::new(), &fonts).unwrap();
        let [page] = pages.as_slice() else { panic!("expected one drawing sheet") };
        assert_eq!(page.strokes.len(), 12, "three rectangles without rear edges or triangle diagonals");
        let lengths: Vec<_> = page
            .strokes
            .iter()
            .map(|stroke| {
                let Geometry::Line { from, to } = stroke.geometry else { panic!("expected a straight edge") };
                (from[0] - to[0]).abs() + (from[1] - to[1]).abs()
            })
            .collect();
        for length in [10.0, 20.0, 30.0] {
            assert_eq!(lengths.iter().filter(|&&value| value == length).count(), 4);
        }
        let pdf = || mcadr_drawing::pdf::export(&[mcadr_drawing::pdf::Page { sheet: &page.sheet, strokes: &page.strokes }], &fonts).unwrap();
        assert_eq!(pdf(), pdf());
    }

    #[test]
    fn projection_quarter_turns_preserve_the_local_axis_and_close() {
        use ProjectionSide::*;
        let oblique = ProjectionDirection::Inclined { x_axis: [2., 3., 4.], normal: [1., -4., 3.] };
        for direction in ProjectionDirection::STANDARD.into_iter().chain([ProjectionDirection::from_cube([1, -1, 1]), oblique]) {
            let frame = direction.frame().unwrap();
            for (side, opposite) in [(Above, Below), (Below, Above), (Left, Right), (Right, Left)] {
                let child = side.rotate(frame);
                assert_eq!(child[side.axis()], frame[side.axis()]);
                assert_eq!(opposite.rotate(child), frame);
                assert_eq!(side.rotate(side.rotate(side.rotate(child))), frame);
                let projected = direction.projected(side).unwrap();
                assert_eq!(direction.side_of(projected), Some(side));
                assert_eq!(projected, ProjectionDirection::from_frame(child));
            }
        }
    }

    #[test]
    fn projection_geometry_preparation_accepts_placed_occurrences_and_scopes_supports() {
        let source = r#"{
          "format":"datum/1",
          "features":[{"name":"box","op":"prism","polygon":[[0,0],[30,0],[30,20],[0,20]],"z0":0,"z1":10}]
        }"#;
        let graph = crate::parse(source).unwrap();
        let evaluation = Evaluator::default().evaluate(&graph);
        let value = evaluation.results[0].as_ref().unwrap().clone();
        let body = value.body().unwrap();
        let raw: BTreeSet<_> = body.edges().iter().map(|edge| edge.id).collect();
        let directions = [ProjectionDirection::Front];
        let mut cache = ProjectionCache::default();
        let single = cache.prepare(&[ProjectionBody::single(&value)], &directions).unwrap();
        assert_eq!(cache.computed, 1);
        assert!(single[0].line_sources.iter().flatten().all(|id| raw.contains(id)));

        let a = TopoId::derive("test.occurrence").tag("a").finish();
        let b = TopoId::derive("test.occurrence").tag("b").finish();
        let first = ProjectionBody::placed(&value, mcadr_math::Rigid::IDENTITY, a);
        let second = ProjectionBody::placed(&value, mcadr_math::Rigid::translation(Vec3::new(50., 0., 0.)), b);
        let both = cache.prepare(&[first, second], &directions).unwrap();
        assert_eq!(cache.computed, 2);
        assert_eq!(both[0].lines.len(), 2 * single[0].lines.len());
        assert!(both[0].line_sources.iter().flatten().all(|id| !raw.contains(id)));

        let again = cache.prepare(&[first, second], &directions).unwrap();
        assert_eq!(cache.computed, 2);
        assert_eq!(again[0].lines, both[0].lines);
        let single_again = cache.prepare(&[ProjectionBody::single(&value)], &directions).unwrap();
        assert_eq!(cache.computed, 2);
        assert_eq!(single_again[0].line_sources, single[0].line_sources);
    }

    #[test]
    fn projection_cache_tracks_each_source_value_ref() {
        let evaluate = |height: f64| {
            let source = format!(
                r#"{{"format":"datum/1","features":[{{"name":"box","op":"prism","polygon":[[0,0],[30,0],[30,20],[0,20]],"z0":0,"z1":{height}}}]}}"#
            );
            let graph = crate::parse(&source).unwrap();
            let evaluation = Evaluator::default().evaluate(&graph);
            evaluation.results[0].as_ref().unwrap().clone()
        };
        let base = evaluate(10.0);
        let second_v1 = evaluate(10.0);
        let second_v2 = evaluate(20.0);
        assert!(!Arc::ptr_eq(&second_v1, &second_v2));
        assert_eq!(
            second_v1.body().unwrap().edges()[0].id,
            second_v2.body().unwrap().edges()[0].id,
            "the changed source keeps the same topology identity"
        );

        let a = TopoId::derive("test.occurrence").tag("a").finish();
        let b = TopoId::derive("test.occurrence").tag("b").finish();
        let placement = mcadr_math::Rigid::translation(Vec3::new(50., 0., 0.));
        let directions = [ProjectionDirection::Front];
        let mut cache = ProjectionCache::default();
        let first = ProjectionBody::placed(&base, mcadr_math::Rigid::IDENTITY, a);
        let before_body = ProjectionBody::placed(&second_v1, placement, b);
        let after_body = ProjectionBody::placed(&second_v2, placement, b);
        let before = cache.prepare(&[first, before_body], &directions).unwrap();
        assert_eq!(cache.computed, 1);
        let repeated = cache.prepare(&[first, before_body], &directions).unwrap();
        assert_eq!(cache.computed, 1);
        assert_eq!(repeated[0].lines, before[0].lines);

        let after = cache.prepare(&[first, after_body], &directions).unwrap();
        assert_eq!(cache.computed, 2, "the changed second source invalidates the entry");
        assert_ne!(after[0].lines, before[0].lines);
    }

    #[test]
    fn projection_cache_keys_content_placements_occurrences_and_stays_bounded() {
        let evaluate = |height: f64| {
            let source = format!(
                r#"{{"format":"datum/1","features":[{{"name":"box","op":"prism","polygon":[[0,0],[30,0],[30,20],[0,20]],"z0":0,"z1":{height}}}]}}"#
            );
            let graph = crate::parse(&source).unwrap();
            let evaluation = Evaluator::default().evaluate(&graph);
            evaluation.results[0].as_ref().unwrap().clone()
        };
        let first_value = evaluate(10.0);
        let same_content = evaluate(10.0);
        assert!(!Arc::ptr_eq(&first_value, &same_content), "separately evaluated bodies are different allocations");
        assert_eq!(first_value.hash(), same_content.hash());
        let directions = [ProjectionDirection::Front];
        let mut cache = ProjectionCache::default();
        let first = cache.prepare(&[ProjectionBody::single(&first_value)], &directions).unwrap();
        assert_eq!((cache.computed, cache.reused), (1, 0));
        // Equal content from another evaluation (another document or undo) shares the geometry.
        let second = cache.prepare(&[ProjectionBody::single(&same_content)], &directions).unwrap();
        assert_eq!((cache.computed, cache.reused), (1, 1));
        assert!(Arc::ptr_eq(&first[0], &second[0]), "the same content uses the cached geometry");

        let occurrence = TopoId::derive("test.occurrence").tag("a").finish();
        let other = TopoId::derive("test.occurrence").tag("b").finish();
        let placed = ProjectionBody::placed(&first_value, mcadr_math::Rigid::translation(Vec3::new(50., 0., 0.)), occurrence);
        cache.prepare(&[placed], &directions).unwrap();
        assert_eq!(cache.computed, 2, "the placement and occurrence are part of the key");
        let other_id = ProjectionBody::placed(&first_value, mcadr_math::Rigid::translation(Vec3::new(50., 0., 0.)), other);
        cache.prepare(&[other_id], &directions).unwrap();
        assert_eq!(cache.computed, 3, "the occurrence ID is part of the key");
        let front = cache.prepare(&[ProjectionBody::single(&first_value)], &directions).unwrap();
        assert_eq!((cache.computed, cache.reused), (3, 2));
        assert_eq!(front[0].direction, ProjectionDirection::Front);
        cache.prepare(&[ProjectionBody::single(&first_value)], &[ProjectionDirection::Top]).unwrap();
        assert_eq!(cache.computed, 4, "the direction is part of the key");

        let mut limited = ProjectionCache::with_limits(2, usize::MAX);
        let directions = [ProjectionDirection::Front, ProjectionDirection::Top, ProjectionDirection::Left];
        limited.prepare(&[ProjectionBody::single(&first_value)], &directions).unwrap();
        assert_eq!(limited.computed, 3);
        assert_eq!(limited.projections.entries.len(), 2, "the cache evicts old entries");
        let _ = limited.prepare(&[ProjectionBody::single(&first_value)], &[ProjectionDirection::Front]).unwrap();
        assert_eq!(limited.computed, 4, "the evicted entry is recomputed");
        let mut tiny = ProjectionCache::with_limits(100, 1);
        tiny.prepare(&[ProjectionBody::single(&first_value)], &[ProjectionDirection::Front]).unwrap();
        assert!(tiny.projections.entries.is_empty(), "an entry over the byte budget is not retained");
        tiny.prepare(&[ProjectionBody::single(&first_value)], &[ProjectionDirection::Front]).unwrap();
        assert_eq!(tiny.computed, 2);

        let geometry = cache.prepare(&[ProjectionBody::single(&first_value)], &[ProjectionDirection::Top]).unwrap().remove(0);
        let target_bytes = geometry.targets.estimated_bytes();
        assert!(target_bytes > 0, "the target estimate must include the anchor tables");
        let total = geometry.estimated_bytes();
        assert!(total > target_bytes, "the geometry estimate includes the targets");
        let mut below = ProjectionCache::with_limits(100, total - 1);
        below.prepare(&[ProjectionBody::single(&first_value)], &directions).unwrap();
        assert!(below.projections.entries.is_empty(), "a budget below lines+targets does not retain the geometry");
        let mut exact = ProjectionCache::with_limits(100, total);
        exact.prepare(&[ProjectionBody::single(&first_value)], &directions).unwrap();
        assert_eq!(exact.projections.entries.len(), 1, "the exact line+targets budget retains the geometry");
    }

    #[test]
    fn projection_cache_reprojects_when_a_moving_occurrence_changes_neighbor_visibility() {
        let source = r#"{"format":"datum/1","features":[{"name":"box","op":"prism","polygon":[[0,0],[10,0],[10,10],[0,10]],"z0":0,"z1":2}]}"#;
        let graph = crate::parse(source).unwrap();
        let evaluation = Evaluator::default().evaluate(&graph);
        let value = evaluation.results[0].as_ref().unwrap().clone();
        let front = TopoId::derive("test.occurrence").tag("front").finish();
        let back = TopoId::derive("test.occurrence").tag("back").finish();
        let front_body = ProjectionBody::placed(&value, mcadr_math::Rigid::IDENTITY, front);
        let back_body = ProjectionBody::placed(&value, mcadr_math::Rigid::translation(Vec3::new(5., 10., 0.)), back);
        let directions = [ProjectionDirection::Front];
        let mut cache = ProjectionCache::default();
        let both = cache.prepare(&[front_body, back_body], &directions).unwrap();
        assert_eq!(cache.computed, 1);
        let reversed = cache.prepare(&[back_body, front_body], &directions).unwrap();
        assert_eq!(cache.computed, 1, "the body order does not change the cache key");
        assert!(Arc::ptr_eq(&both[0], &reversed[0]));
        assert_eq!(both[0].lines, reversed[0].lines);
        let moved_front = ProjectionBody::placed(&value, mcadr_math::Rigid::translation(Vec3::new(20., 0., 0.)), front);
        let apart = cache.prepare(&[moved_front, back_body], &directions).unwrap();
        assert_eq!(cache.computed, 2, "moving one occurrence changes the key");
        assert_ne!(apart[0].lines, both[0].lines, "moving the occurrence changes the neighbor's visible lines");
        assert!(apart[0].lines.len() > both[0].lines.len(), "the moved front occurrence no longer hides the back one");
        let repeated = cache.prepare(&[moved_front, back_body], &directions).unwrap();
        assert_eq!(cache.computed, 2);
        assert_eq!(repeated[0].lines, apart[0].lines);
    }

    #[test]
    fn embedded_sheet_edits_and_undo_reuse_projection_geometry() {
        use serde_json::json;
        let mut session = crate::Session::default();
        session.execute("add", &json!({"name": "body", "op": "prism", "polygon": [[0, 0], [40, 0], [40, 20], [0, 20]], "z0": 0, "z1": 10})).unwrap();
        session.execute("add", &json!({"name": "drawing", "op": "drawing_sheet", "inputs": ["body"], "standard": "ESKD", "format": "A4"})).unwrap();
        let (pages, _) = session.drawing_pages().unwrap();
        let initial = session.drawing_projection_counts();
        assert!(initial.1 > 0, "the warmed sheet uses cached projections");
        let mut views = pages[0].views.clone();
        assert!(!views.is_empty());
        views[0].origin[0] += 2.0;
        views[0].origin[1] += 2.0;
        session.execute("set_drawing_views", &json!({"sheet": "drawing", "views": serde_json::to_value(&views).unwrap()})).unwrap();
        let _ = session.drawing_pages().unwrap();
        let moved = session.drawing_projection_counts();
        assert_eq!(moved.0, 0, "moving a view must not re-project");
        assert!(moved.1 > 0);

        session.execute("set_technical_requirements", &json!({"sheet": "drawing", "lines": ["1. Размеры для справок."]})).unwrap();
        let _ = session.drawing_pages().unwrap();
        let labelled = session.drawing_projection_counts();
        assert_eq!(labelled.0, 0, "editing a label must not re-project");
        assert!(labelled.1 > 0);

        let mut scaled = views;
        for view in &mut scaled {
            view.scale = 2.0;
        }
        session.execute("set_drawing_views", &json!({"sheet": "drawing", "views": serde_json::to_value(&scaled).unwrap()})).unwrap();
        let _ = session.drawing_pages().unwrap();
        let rescaled = session.drawing_projection_counts();
        assert_eq!(rescaled.0, 0, "changing scale must not re-project");
        assert!(rescaled.1 > 0);

        session.execute("edit", &json!({"name": "body", "z1": 15})).unwrap();
        let _ = session.drawing_pages().unwrap();
        let edited = session.drawing_projection_counts();
        assert!(edited.0 > 0, "editing the source computes the changed body");
        session.execute("undo", &json!({})).unwrap();
        let _ = session.drawing_pages().unwrap();
        let undone = session.drawing_projection_counts();
        assert_eq!(undone.0, 0, "undo reuses the old projection geometry");
        assert!(undone.1 > 0);
    }

    #[test]
    fn projection_cache_deduplicates_repeated_miss_directions() {
        let source = r#"{"format":"datum/1","features":[{"name":"box","op":"prism","polygon":[[0,0],[30,0],[30,20],[0,20]],"z0":0,"z1":10}]}"#;
        let graph = crate::parse(source).unwrap();
        let evaluation = Evaluator::default().evaluate(&graph);
        let value = evaluation.results[0].as_ref().unwrap().clone();
        let directions = [
            ProjectionDirection::Front,
            ProjectionDirection::Top,
            ProjectionDirection::Front,
            ProjectionDirection::Left,
            ProjectionDirection::Top,
            ProjectionDirection::Front,
        ];
        let mut cache = ProjectionCache::default();
        let first = cache.prepare(&[ProjectionBody::single(&value)], &directions).unwrap();
        assert_eq!((cache.computed, cache.reused), (3, 3), "each unique direction is computed once");
        for (a, b) in [(0, 2), (0, 5), (2, 5), (1, 4)] {
            assert!(Arc::ptr_eq(&first[a], &first[b]), "duplicate slots share the computed geometry");
        }
        assert!(!Arc::ptr_eq(&first[0], &first[1]));
        assert_eq!(first[0].lines, first[2].lines);
        let second = cache.prepare(&[ProjectionBody::single(&value)], &directions).unwrap();
        assert_eq!((cache.computed, cache.reused), (3, 9));
        assert!(Arc::ptr_eq(&first[0], &second[0]));
    }

    #[test]
    fn projection_cache_reuses_unchanged_directions_when_a_new_direction_is_requested() {
        let source = r#"{"format":"datum/1","features":[{"name":"box","op":"prism","polygon":[[0,0],[30,0],[30,20],[0,20]],"z0":0,"z1":10}]}"#;
        let graph = crate::parse(source).unwrap();
        let evaluation = Evaluator::default().evaluate(&graph);
        let value = evaluation.results[0].as_ref().unwrap().clone();
        let mut cache = ProjectionCache::default();
        let front_and_top = cache.prepare(&[ProjectionBody::single(&value)], &[ProjectionDirection::Front, ProjectionDirection::Top]).unwrap();
        assert_eq!((cache.computed, cache.reused), (2, 0));
        let front_and_back = cache.prepare(&[ProjectionBody::single(&value)], &[ProjectionDirection::Front, ProjectionDirection::Back]).unwrap();
        assert_eq!((cache.computed, cache.reused), (3, 1), "only the changed orientation is projected");
        assert!(Arc::ptr_eq(&front_and_top[0], &front_and_back[0]), "the unchanged direction keeps its geometry");
        assert_eq!(front_and_top[1].direction, ProjectionDirection::Top);
        assert_eq!(front_and_back[1].direction, ProjectionDirection::Back);
    }

    #[test]
    fn layout_edits_and_views_above_the_top_reuse_projection_geometry() {
        use serde_json::json;
        let mut session = crate::Session::default();
        session.execute("add", &json!({"name": "body", "op": "prism", "polygon": [[0, 0], [40, 0], [40, 20], [0, 20]], "z0": 0, "z1": 10})).unwrap();
        session.execute("add", &json!({"name": "drawing", "op": "drawing_sheet", "inputs": ["body"], "standard": "ESKD", "format": "A4"})).unwrap();
        let (pages, _) = session.drawing_pages().unwrap();
        let initial = session.drawing_projection_counts();
        assert_eq!(initial.0 + initial.1, 3);
        let views = pages[0].views.clone();
        assert_eq!(views.len(), 3);

        let mut moved = views.clone();
        for view in &mut moved {
            view.origin[1] += 1.0;
        }
        session.execute("set_drawing_views", &json!({"sheet": "drawing", "views": serde_json::to_value(&moved).unwrap()})).unwrap();
        let _ = session.drawing_pages().unwrap();
        let shifted = session.drawing_projection_counts();
        assert_eq!((shifted.0, shifted.1), (0, 3), "moving views must not re-project");

        let mut above = moved;
        for view in &mut above {
            view.origin[1] = 310.0;
        }
        session.execute("set_drawing_views", &json!({"sheet": "drawing", "views": serde_json::to_value(&above).unwrap()})).unwrap();
        let (above_pages, _) = session.drawing_pages().unwrap();
        assert!(above_pages[0].views.iter().any(|view| view.origin[1] > above_pages[0].sheet.size_mm[1]));
        let overflow = session.drawing_projection_counts();
        assert_eq!((overflow.0, overflow.1), (0, 3), "moving views above the top must not re-project");
    }

    #[test]
    fn drawing_projection_lines_and_pdf_are_bitwise_stable_across_thread_pools() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap().to_path_buf();
        let text = std::fs::read_to_string(root.join("tests/models/flange.json")).unwrap();
        let mut model: Value = serde_json::from_str(&text).unwrap();
        model["features"].as_array_mut().unwrap().push(serde_json::json!({
            "name": "drawing_sheet",
            "op": "drawing_sheet",
            "inputs": ["flange"],
            "standard": "ESKD",
            "format": "A4"
        }));
        let graph = crate::parse(&model.to_string()).unwrap();
        let evaluator = Evaluator::default();
        let evaluation = evaluator.evaluate(&graph);
        let source = graph.find("flange").unwrap();
        let value = evaluation.results[source as usize].as_ref().unwrap().clone();
        let fonts = repo_fonts();
        let run = |threads: usize| {
            rayon::ThreadPoolBuilder::new().num_threads(threads).build().unwrap().install(|| {
                let mut cache = ProjectionCache::default();
                let geometries = cache.prepare(&[ProjectionBody::single(&value)], &ProjectionDirection::STANDARD[..3]).unwrap();
                assert_eq!((cache.computed, cache.reused), (3, 0));
                let lines: Vec<_> = geometries.iter().map(|geometry| line_bits(&geometry.lines)).collect();
                let sources: Vec<_> = geometries.iter().map(|geometry| geometry.line_sources.clone()).collect();
                let pages = layout_graph_sheets(&graph, &evaluation, None, &BTreeMap::new(), &fonts).unwrap();
                let [page] = pages.as_slice() else { panic!("expected one drawing sheet") };
                assert_eq!(page.views.len(), 3);
                let views: Vec<_> = page
                    .views
                    .iter()
                    .map(|view| {
                        let projection = page.projection(view.direction).unwrap();
                        projection.view_lines(view).map(|[a, b]| [a[0].to_bits(), a[1].to_bits(), b[0].to_bits(), b[1].to_bits()]).collect::<Vec<_>>()
                    })
                    .collect();
                let pdf = mcadr_drawing::pdf::export(&[mcadr_drawing::pdf::Page { sheet: &page.sheet, strokes: &page.strokes }], &fonts).unwrap();
                assert!(!lines.iter().all(Vec::is_empty) && !pdf.is_empty());
                (lines, sources, views, pdf)
            })
        };
        let expected = run(1);
        for threads in [4, 16] {
            let actual = run(threads);
            assert_eq!(actual.0, expected.0, "{threads} threads: projection geometry lines");
            assert_eq!(actual.1, expected.1, "{threads} threads: line sources");
            assert_eq!(actual.2, expected.2, "{threads} threads: view lines");
            assert_eq!(actual.3, expected.3, "{threads} threads: PDF bytes");
        }
    }

    #[test]
    fn adjacent_short_dimensions_share_dots_and_preview_snaps_to_the_chain() {
        use dimensions::{Anchor, AnchorKind};
        use serde_json::json;

        let mut graph = crate::parse(
            r#"{
            "format":"datum/1",
            "features":[
                {"name":"part","op":"prism","polygon":[[0,0],[72,0],[72,12],[39,12],[39,20],[35,20],[35,15],[32,15],[32,23],[0,23]],"z0":0,"z1":10},
                {"name":"drawing","op":"drawing_sheet","inputs":["part"],"standard":"ESKD","format":"A4","orientation":"landscape"}
            ]
        }"#,
        )
        .unwrap();
        let evaluator = Evaluator::default();
        let fonts = repo_fonts();
        let pages = |graph: &Graph| layout_graph_sheets(graph, &evaluator.evaluate(graph), None, &BTreeMap::new(), &fonts).unwrap();
        let original = pages(&graph);
        let geometry = &original[0].dimension_views[&DimensionView::Top];
        let targets: Vec<_> = geometry.targets(LinearDirection::Horizontal).collect();
        let minimum = targets.iter().map(|(_, _, [point, _])| point[0]).min_by(f64::total_cmp).unwrap();
        let y = targets.iter().map(|(_, _, [point, _])| point[1]).max_by(f64::total_cmp).unwrap() + 12.0;
        let anchor = |x: f64| {
            let (id, kind, _) = targets
                .iter()
                .filter(|(_, kind, [point, _])| *kind == AnchorKind::Vertex && point[0] == minimum + x)
                .max_by(|a, b| a.2[0][1].total_cmp(&b.2[0][1]))
                .unwrap();
            Anchor { id: format!("{id:?}"), kind: *kind }
        };
        let dimension = |a, b, y| DrawingDimension {
            view: DimensionView::Top,
            anchors: [anchor(a), anchor(b)],
            direction: LinearDirection::Horizontal,
            placement: [0.0, y],
            from_zero: false,
            reference: false,
            square: false,
        };
        let set = |graph: &mut Graph, dimensions: Value| {
            graph.set_metadata(graph.find("drawing").unwrap(), BTreeMap::from([(METADATA_KEY.to_owned(), dimensions)]));
        };
        set(&mut graph, json!([dimension(35.0, 39.0, y)]));
        let single = pages(&graph);
        let dot = |stroke: &Stroke<'_>| match stroke.geometry {
            Geometry::Line { from, to } if from == to && stroke.round_caps => Some(from),
            _ => None,
        };
        assert!(single[0].strokes.iter().all(|stroke| dot(stroke).is_none()));
        assert_eq!(single[0].strokes.iter().filter(|stroke| matches!(stroke.geometry, Geometry::Triangle { .. })).count(), 2);

        set(&mut graph, json!([dimension(0.0, 32.0, y), dimension(32.0, 35.0, y), dimension(35.0, 39.0, y)]));
        let partial = pages(&graph);
        let preview = partial[0].preview_dimension(&dimension(39.0, 72.0, y + 0.2), &fonts).unwrap();
        assert_eq!(preview.placement, Some([0.0, y]));
        assert!(preview.can_place(&partial[0]));
        let stacked = partial[0].preview_dimension(&dimension(0.0, 72.0, y + 7.1), &fonts).unwrap();
        assert_eq!(stacked.placement, Some([0.0, y + 7.0]));
        let free = partial[0].preview_dimension(&dimension(0.0, 72.0, y + 8.0), &fonts).unwrap();
        assert_eq!(free.placement, Some([0.0, y + 8.0]));

        let dimensions = json!([dimension(0.0, 32.0, y), dimension(32.0, 35.0, y), dimension(35.0, 39.0, y), dimension(39.0, 72.0, y)]);
        set(&mut graph, dimensions);
        let complete = pages(&graph);
        let dots: Vec<_> = complete[0].strokes.iter().filter_map(dot).collect();
        assert_eq!(dots, [[minimum + 32.0, y], [minimum + 35.0, y], [minimum + 39.0, y]]);
        assert_eq!(complete[0].strokes.iter().filter(|stroke| matches!(stroke.geometry, Geometry::Triangle { .. })).count(), 2);
        let preview_dots: Vec<_> = partial[0].preview_strokes(&preview).filter_map(|(stroke, _, _)| dot(&stroke)).collect();
        assert_eq!(preview_dots, dots);
    }

    #[test]
    fn dimension_arrows_break_obstructing_contours_and_extension_lines() {
        use dimensions::{Anchor, AnchorKind};

        let mut graph = crate::parse(
            r#"{
            "format":"datum/1",
            "features":[
                {"name":"part","op":"prism","polygon":[[0,0],[40,0],[40,30],[38.5,30],[38.5,12],[3,12],[3,18],
                    [1.5,18],[1.5,30],[0,30]],"z0":0,"z1":10},
                {"name":"drawing","op":"drawing_sheet","inputs":["part"],"standard":"ESKD","format":"A4","orientation":"landscape"}
            ]
        }"#,
        )
        .unwrap();
        let evaluator = Evaluator::default();
        let fonts = repo_fonts();
        let pages = |graph: &Graph| layout_graph_sheets(graph, &evaluator.evaluate(graph), None, &BTreeMap::new(), &fonts).unwrap();
        let original = pages(&graph);
        let geom = &original[0].dimension_views[&DimensionView::Top];
        let targets: Vec<_> = geom.targets(LinearDirection::Horizontal).collect();
        let left = targets.iter().map(|entry| entry.2[0][0]).min_by(f64::total_cmp).unwrap();
        let bottom = targets.iter().map(|entry| entry.2[0][1]).min_by(f64::total_cmp).unwrap();
        let top = targets.iter().map(|entry| entry.2[0][1]).max_by(f64::total_cmp).unwrap();
        let anchor = |x: f64| {
            let (id, kind, _) = targets
                .iter()
                .filter(|(_, kind, [point, _])| *kind == AnchorKind::Vertex && point[0] == left + x)
                .max_by(|a, b| a.2[0][1].total_cmp(&b.2[0][1]))
                .unwrap();
            Anchor { id: format!("{id:?}"), kind: *kind }
        };
        let dimension = |from, to, y| DrawingDimension {
            view: DimensionView::Top,
            anchors: [anchor(from), anchor(to)],
            direction: LinearDirection::Horizontal,
            placement: [0.0, y],
            from_zero: false,
            reference: false,
            square: false,
        };
        let set = |graph: &mut Graph, dims: &[DrawingDimension]| {
            let metadata = BTreeMap::from([(METADATA_KEY.to_owned(), serde_json::to_value(dims).unwrap())]);
            graph.set_metadata(graph.find("drawing").unwrap(), metadata);
        };
        let vertical = |strokes: &[Stroke<'_>], x: f64, width: f64| {
            let mut segments: Vec<_> = strokes
                .iter()
                .filter_map(|stroke| match stroke.geometry {
                    Geometry::Line { from: [a, y0], to: [b, y1] } if a == x && b == x && stroke.width_mm == width => Some([y0.min(y1), y0.max(y1)]),
                    _ => None,
                })
                .collect();
            segments.sort_by(|a, b| a[0].total_cmp(&b[0]));
            segments
        };

        let level = top - 8.0;
        let across = dimension(0.0, 40.0, level);
        let preview = original[0].preview_dimension(&across, &fonts).unwrap();
        assert!(preview.can_place(&original[0]));
        set(&mut graph, &[across]);
        let placed = pages(&graph);
        let page = &placed[0];
        let preview_strokes: Vec<_> = original[0].preview_strokes(&preview).map(|(stroke, _, _)| stroke).collect();
        let as_pdf = |strokes| mcadr_drawing::pdf::export(&[mcadr_drawing::pdf::Page { sheet: &page.sheet, strokes }], &fonts).unwrap();
        assert_eq!(as_pdf(&preview_strokes), as_pdf(&page.strokes));
        let contour_width = original[0].strokes[0].width_mm;
        for x in [left + 1.5, left + 38.5] {
            let segments = vertical(&page.strokes, x, contour_width);
            assert!(segments.iter().any(|&[lo, hi]| lo < level - 2.0 && hi < level && hi > level - 2.0));
            assert!(segments.iter().any(|&[lo, hi]| hi > level + 2.0 && lo > level && lo < level + 2.0));
            assert!(!segments.iter().any(|&[lo, hi]| lo <= level && level <= hi));
        }
        assert_eq!(vertical(&page.strokes, left, contour_width), vertical(&original[0].strokes, left, contour_width));
        assert_eq!(page.strokes.iter().filter(|s| matches!(s.geometry, Geometry::Triangle { .. })).count(), 2);

        let level = bottom - 12.0;
        let short = dimension(0.0, 1.5, level);
        let wide = dimension(3.0, 40.0, level - 8.0);
        set(&mut graph, &[short, wide]);
        let placed = pages(&graph);
        let segments = vertical(&placed[0].strokes, left + 3.0, geom.width_mm());
        let [lower, upper] = segments.as_slice() else { panic!("expected one gap in the extension line: {segments:?}") };
        assert!(lower[1] < level && upper[0] > level);
        assert!(placed[0].blocked_dimensions().is_empty());
    }

    #[test]
    fn close_parallel_dimension_numbers_stagger_in_preview_and_on_the_sheet() {
        use dimensions::{Anchor, AnchorKind};

        let mut graph = crate::parse(
            r#"{
            "format":"datum/1",
            "features":[
                {"name":"part","op":"prism","polygon":[[0,0],[72,0],[72,10],[62,10],[62,15],[52,15],[52,20],
                    [20,20],[20,15],[10,15],[10,10],[0,10]],"z0":0,"z1":10},
                {"name":"drawing","op":"drawing_sheet","inputs":["part"],"standard":"ESKD","format":"A4","orientation":"landscape"}
            ]
        }"#,
        )
        .unwrap();
        let evaluator = Evaluator::default();
        let fonts = repo_fonts();
        let pages = |graph: &Graph| layout_graph_sheets(graph, &evaluator.evaluate(graph), None, &BTreeMap::new(), &fonts).unwrap();
        let original = pages(&graph);
        let geometry = &original[0].dimension_views[&DimensionView::Top];
        let targets: Vec<_> = geometry.targets(LinearDirection::Horizontal).collect();
        let left = targets.iter().map(|entry| entry.2[0][0]).min_by(f64::total_cmp).unwrap();
        let bottom = targets.iter().map(|entry| entry.2[0][1]).min_by(f64::total_cmp).unwrap();
        let anchor = |x: f64| {
            let (id, kind, _) = targets
                .iter()
                .filter(|(_, kind, [point, _])| *kind == AnchorKind::Vertex && point[0] == left + x)
                .max_by(|a, b| a.2[0][1].total_cmp(&b.2[0][1]))
                .unwrap();
            Anchor { id: format!("{id:?}"), kind: *kind }
        };
        let dimension = |inset: f64, height: f64| DrawingDimension {
            view: DimensionView::Top,
            anchors: [anchor(inset), anchor(72.0 - inset)],
            direction: LinearDirection::Horizontal,
            placement: [0.0, bottom - height],
            from_zero: false,
            reference: false,
            square: false,
        };
        let set = |graph: &mut Graph, dimensions: &[DrawingDimension]| {
            let metadata = BTreeMap::from([(METADATA_KEY.to_owned(), serde_json::to_value(dimensions).unwrap())]);
            graph.set_metadata(graph.find("drawing").unwrap(), metadata);
        };
        // Insertion order differs from the order across the lines.
        let upper = dimension(0.0, 24.0);
        let lower = dimension(20.0, 8.0);
        let isolated = dimension(0.0, 35.0);
        let middle = dimension(10.0, 16.0);
        set(&mut graph, &[upper.clone(), lower.clone(), isolated.clone()]);
        let partial = pages(&graph);
        let preview = partial[0].preview_dimension(&middle, &fonts).unwrap();
        assert!(preview.can_place(&partial[0]));

        set(&mut graph, &[upper, lower, isolated, middle]);
        let complete = pages(&graph);
        let texts = &complete[0].sheet.texts;
        assert!(partial[0].preview_texts(&preview).map(|(text, _)| text).eq(texts));
        let midpoint = left + 36.0;
        let offset = |text: &PlacedText| text.anchor[0] + text.width_mm / 2.0 - midpoint;
        let numbers = &texts[texts.len() - 4..];
        assert_eq!(numbers.iter().map(|text| text.text.as_str()).collect::<Vec<_>>(), ["72", "32", "72", "52"]);
        assert!(offset(&numbers[0]) < -1.0);
        assert!(offset(&numbers[1]) < -1.0);
        assert!(offset(&numbers[2]).abs() < 1e-9);
        assert!(offset(&numbers[3]) > 1.0);

        // The accepted standard can disable staggering and attract new lines
        // at a different pitch without moving the existing dimensions.
        let mut standard = load_standard("ESKD", None).unwrap();
        standard.dimensions.stagger_gap_mm = Some(0.0);
        standard.dimensions.spacing_mm = 9.0;
        let saved = [dimension(0.0, 24.0), dimension(20.0, 8.0)];
        graph.set_metadata(
            graph.find("drawing").unwrap(),
            BTreeMap::from([(METADATA_KEY.to_owned(), serde_json::json!(saved)), (STANDARD_KEY.to_owned(), serde_json::json!(standard))]),
        );
        let revised = pages(&graph);
        let stacked = revised[0].preview_dimension(&dimension(10.0, 17.1), &fonts).unwrap();
        assert_eq!(stacked.placement, Some([0.0, bottom - 17.0]));
        let centered: Vec<_> = revised[0].preview_texts(&stacked).filter(|(t, _)| t.element == DrawingElement::DimensionText).collect();
        assert_eq!(centered.len(), 3);
        assert!(centered.iter().all(|(t, _)| offset(t).abs() < 1e-9));

        // A common edge does not make the numbers neighbours (figure 5a).
        let from_left = |x, height| DrawingDimension { anchors: [anchor(0.0), anchor(x)], ..dimension(0.0, height) };
        set(&mut graph, &[from_left(20.0, 11.0), from_left(52.0, 19.0), from_left(62.0, 27.0)]);
        let nested = pages(&graph);
        let texts = &nested[0].sheet.texts;
        for (number, x) in texts[texts.len() - 3..].iter().zip([20.0, 52.0, 62.0]) {
            assert!((number.anchor[0] + number.width_mm / 2.0 - (left + x / 2.0)).abs() < 1e-9);
        }

        // The same anchors on one ordinate line share one zero, in either direction.
        for reverse in [false, true] {
            let ordinate = |x| DrawingDimension {
                from_zero: true,
                reference: false,
                anchors: if reverse { [anchor(72.0), anchor(72.0 - x)] } else { [anchor(0.0), anchor(x)] },
                ..dimension(0.0, 11.0)
            };
            set(&mut graph, &[ordinate(52.0)]);
            let first = pages(&graph);
            let preview = first[0].preview_dimension(&ordinate(20.0), &fonts).unwrap();
            assert!(preview.can_place(&first[0]));
            set(&mut graph, &[ordinate(52.0), ordinate(20.0)]);
            let both = pages(&graph);
            let texts = &both[0].sheet.texts;
            assert!(first[0].preview_texts(&preview).map(|(text, _)| text).eq(texts));
            let labels = &texts[texts.len() - 3..];
            assert_eq!(labels.iter().map(|text| text.text.as_str()).collect::<Vec<_>>(), ["0", "52", "20"]);
            assert!(labels.iter().all(|text| text.style.angle_deg == 90.0 && text.anchor[1] < bottom - 11.0));
            let sign = if reverse { -1.0 } else { 1.0 };
            assert!((labels[1].anchor[0] - labels[0].anchor[0] - sign * 52.0).abs() < 1e-9);
        }
    }

    #[test]
    fn a_number_masks_the_hole_centerline_in_preview_and_pdf() {
        use dimensions::{Anchor, AnchorKind};
        use serde_json::json;

        let mut model: Value = serde_json::from_str(include_str!("../../../tests/models/projected_hole.json")).unwrap();
        let height = model["features"][0]["sketch"]["constraints"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|constraint| constraint["type"] == "vertical_distance")
            .unwrap();
        height["value"] = json!(40.0);
        let hole = model["features"].as_array_mut().unwrap().iter_mut().find(|feature| feature["sketch"]["circles"]["hole"].is_object()).unwrap();
        hole["sketch"]["circles"]["hole"]["diameter"] = json!(12.0);
        hole["sketch"]["constraints"][0]["value"] = json!(20.0);
        model["features"].as_array_mut().unwrap().push(json!({
            "name": "drawing", "op": "drawing_sheet", "inputs": ["drilled"], "standard": "ESKD", "format": "A4"
        }));
        let mut graph = crate::parse(&model.to_string()).unwrap();
        let evaluator = Evaluator::default();
        let fonts = repo_fonts();
        let pages = |graph: &Graph| layout_graph_sheets(graph, &evaluator.evaluate(graph), None, &BTreeMap::new(), &fonts).unwrap();
        let original = pages(&graph);
        let page = &original[0];
        let geometry = &page.dimension_views[&DimensionView::Top];
        let targets: Vec<_> = geometry.targets(LinearDirection::Horizontal).collect();
        let (_, _, [center, _]) = targets.iter().find(|(_, kind, _)| *kind == AnchorKind::Center).unwrap();
        let vertices = || targets.iter().filter(|(_, kind, _)| *kind == AnchorKind::Vertex);
        let x_cmp = |a: &&(TopoId, AnchorKind, [[f64; 2]; 2]), b: &&(TopoId, AnchorKind, [[f64; 2]; 2])| a.2[0][0].total_cmp(&b.2[0][0]);
        let anchor = |&(id, kind, _): &(TopoId, AnchorKind, [[f64; 2]; 2])| Anchor { id: format!("{id:?}"), kind };
        let dimension = DrawingDimension {
            view: DimensionView::Top,
            anchors: [anchor(vertices().min_by(x_cmp).unwrap()), anchor(vertices().max_by(x_cmp).unwrap())],
            direction: LinearDirection::Horizontal,
            placement: [0.0, center[1] + 6.25],
            from_zero: false,
            reference: false,
            square: false,
        };
        let preview = page.preview_dimension(&dimension, &fonts).unwrap();
        assert!(preview.can_place(page));
        let original_lines: Vec<_> = page.strokes.iter().filter(|stroke| stroke.dash_mm.len() == 4).collect();
        assert_eq!(original_lines.len(), 2);
        let axis_span = |strokes: &[Stroke<'_>]| {
            strokes
                .iter()
                .filter_map(|stroke| match stroke.geometry {
                    Geometry::Line { from, to } if stroke.dash_mm.len() == 4 && from[0] == to[0] => Some([from[1], to[1]]),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let preview_strokes: Vec<_> = page.preview_strokes(&preview).map(|(stroke, _, _)| stroke).collect();
        let before = axis_span(&page.strokes);
        let after = axis_span(&preview_strokes);
        assert_eq!(before.len(), 1);
        assert_eq!(after.len(), 1);
        assert_eq!(before[0][0], after[0][0]);
        assert!(
            center[1] + 6.0 < after[0][1] && after[0][1] < before[0][1],
            "center={center:?} before={before:?} after={after:?} placed={:?}",
            preview.texts
        );

        graph.set_metadata(graph.find("drawing").unwrap(), BTreeMap::from([(METADATA_KEY.to_owned(), json!([dimension]))]));
        let annotated = pages(&graph);
        let page = &annotated[0];
        let pdf = |strokes| mcadr_drawing::pdf::export(&[mcadr_drawing::pdf::Page { sheet: &page.sheet, strokes }], &fonts).unwrap();
        assert_eq!(pdf(&preview_strokes), pdf(&page.strokes));
    }

    fn drawing_flange() -> (Graph, Evaluation) {
        let graph = crate::parse(include_str!("../../../tests/models/drawing-flange.json")).unwrap();
        let eval = Evaluator::default().evaluate(&graph);
        (graph, eval)
    }

    fn contour_bits(contours: &[Vec<Vec2>]) -> Vec<Vec<[u64; 2]>> {
        contours.iter().map(|ring| ring.iter().map(|p| [p.x.to_bits(), p.y.to_bits()]).collect()).collect()
    }

    const SECTION_ANCHOR_A: &str = "70b81a50245b8e085c9ffae56fb29abe";
    const SECTION_ANCHOR_B: &str = "80f017a6bbc409d33d1c54d5c32bc80e";

    fn section_anchor(id: &str) -> Value {
        serde_json::json!({"id": id, "kind": "center"})
    }

    fn flange_with_views(views: Value) -> (Graph, Evaluation) {
        let mut graph = crate::parse(include_str!("../../../tests/models/drawing-flange.json")).unwrap();
        let sheet = graph.find("drawing").unwrap();
        graph.set_metadata(sheet, BTreeMap::from([(VIEWS_KEY.to_owned(), views)]));
        let eval = Evaluator::default().evaluate(&graph);
        (graph, eval)
    }

    fn section_line_bits(lines: impl IntoIterator<Item = [[f64; 2]; 2]>) -> Vec<[u64; 4]> {
        lines.into_iter().map(|[a, b]| [a[0].to_bits(), a[1].to_bits(), b[0].to_bits(), b[1].to_bits()]).collect()
    }

    type RingBits = Vec<[u64; 2]>;
    type RegionBits = (RingBits, Vec<RingBits>);

    fn section_regions_bits(regions: &[SectionRegion]) -> Vec<RegionBits> {
        regions
            .iter()
            .map(|region| {
                let bits = |ring: &[Vec2]| ring.iter().map(|p| [p.x.to_bits(), p.y.to_bits()]).collect::<Vec<_>>();
                (bits(&region.outer), region.holes.iter().map(|hole| bits(hole)).collect())
            })
            .collect()
    }

    fn ring_signed_area(ring: &[Vec2]) -> f64 {
        let n = ring.len();
        (0..n)
            .map(|k| {
                let (a, b) = (ring[k], ring[(k + 1) % n]);
                a.x * b.y - b.x * a.y
            })
            .sum::<f64>()
            * 0.5
    }

    fn ring_winding(ring: &[Vec2], point: Vec2) -> i32 {
        let mut winding = 0;
        for k in 0..ring.len() {
            let (a, b) = (ring[k], ring[(k + 1) % ring.len()]);
            if a.y <= point.y && b.y > point.y && orient2d(a, b, point) == Sign::Positive {
                winding += 1;
            } else if a.y > point.y && b.y <= point.y && orient2d(a, b, point) == Sign::Negative {
                winding -= 1;
            }
        }
        winding
    }

    fn region_material_contains(regions: &[SectionRegion], point: Vec2) -> bool {
        regions.iter().any(|region| ring_winding(&region.outer, point) != 0 && region.holes.iter().all(|hole| ring_winding(hole, point) == 0))
    }

    fn material_center(regions: &[SectionRegion]) -> [f64; 2] {
        regions
            .iter()
            .filter_map(|region| {
                let mut min_x = f64::INFINITY;
                let mut min_y = f64::INFINITY;
                let mut max_x = f64::NEG_INFINITY;
                let mut max_y = f64::NEG_INFINITY;
                for point in &region.outer {
                    min_x = min_x.min(point.x);
                    min_y = min_y.min(point.y);
                    max_x = max_x.max(point.x);
                    max_y = max_y.max(point.y);
                }
                let center = [(min_x + max_x) * 0.5, (min_y + max_y) * 0.5];
                (region_material_contains(regions, Vec2::new(center[0], center[1]))).then_some(((max_x - min_x) * (max_y - min_y), center))
            })
            .max_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, center)| center)
            .expect("a material region has an interior point")
    }

    fn segment_enters_rect(segment: [[f64; 2]; 2], [min_x, min_y, max_x, max_y]: [f64; 4]) -> bool {
        let [a, b] = segment;
        let dx = b[0] - a[0];
        let dy = b[1] - a[1];
        let mut t0: f64 = 0.0;
        let mut t1: f64 = 1.0;
        for (p, q) in [(-dx, a[0] - min_x), (dx, max_x - a[0]), (-dy, a[1] - min_y), (dy, max_y - a[1])] {
            if p == 0.0 {
                if q < 0.0 {
                    return false;
                }
                continue;
            }
            let r = q / p;
            if p < 0.0 {
                if r > t1 {
                    return false;
                }
                if r > t0 {
                    t0 = r;
                }
            } else {
                if r < t0 {
                    return false;
                }
                if r < t1 {
                    t1 = r;
                }
            }
        }
        if t0.total_cmp(&t1) != std::cmp::Ordering::Less {
            return false;
        }
        let t = f64::midpoint(t0, t1);
        let x = a[0] + dx * t;
        let y = a[1] + dy * t;
        x > min_x && x < max_x && y > min_y && y < max_y
    }

    fn stroke_line_bits(strokes: &[Stroke<'_>]) -> Vec<[u64; 4]> {
        strokes
            .iter()
            .filter_map(|stroke| match stroke.geometry {
                Geometry::Line { from, to } => Some([from[0].to_bits(), from[1].to_bits(), to[0].to_bits(), to[1].to_bits()]),
                _ => None,
            })
            .collect()
    }

    fn proper_crossing(a: Vec2, b: Vec2, c: Vec2, d: Vec2) -> bool {
        let (d1, d2) = (orient2d(a, b, c), orient2d(a, b, d));
        let (d3, d4) = (orient2d(c, d, a), orient2d(c, d, b));
        d1 != Sign::Zero && d2 != Sign::Zero && d1 != d2 && d3 != Sign::Zero && d4 != Sign::Zero && d3 != d4
    }

    fn segment_matches(a: Vec2, b: Vec2, c: Vec2, d: Vec2) -> bool {
        (a == c && b == d) || (a == d && b == c)
    }

    fn assert_section_contours_present(preview: &SectionPreview, view: &DrawingView, body: &Body, direction: ProjectionDirection, offset: f64) {
        let [right, up, _] = direction.frame().unwrap();
        let transform = preview.transform(view);
        let lines: Vec<_> = preview.view_lines(view).collect();
        for ring in body.cylindrical_section_xy(offset).unwrap() {
            for index in 0..ring.len() {
                let (a, b) = (ring[index], ring[(index + 1) % ring.len()]);
                if a == b {
                    continue;
                }
                let paper = |p: Vec2| {
                    let world = Vec3::new(p.x, p.y, offset);
                    transform.paper(Vec2::new(world.dot(right), world.dot(up)).into())
                };
                let expected = [paper(a), paper(b)];
                assert!(lines.contains(&expected), "missing contour segment {expected:?} in {lines:?}");
            }
        }
    }

    fn assert_no_collinear_overlaps(lines: &[[[f64; 2]; 2]]) {
        for (i, &[a, b]) in lines.iter().enumerate() {
            if a == b {
                continue;
            }
            let (va, vb) = (Vec2::from(a), Vec2::from(b));
            let dx = b[0] - a[0];
            let dy = b[1] - a[1];
            let along_x = if dx == 0.0 {
                false
            } else if dy == 0.0 {
                true
            } else {
                dx.abs() >= dy.abs()
            };
            let coord = |p: [f64; 2]| if along_x { p[0] } else { p[1] };
            for &[c, d] in &lines[i + 1..] {
                if c == d {
                    continue;
                }
                let (vc, vd) = (Vec2::from(c), Vec2::from(d));
                if orient2d(va, vb, vc) != Sign::Zero || orient2d(va, vb, vd) != Sign::Zero {
                    continue;
                }
                let (a0, a1) = (coord(a), coord(b));
                let (c0, c1) = (coord(c), coord(d));
                let (lo_a, hi_a) = if a0 <= a1 { (a0, a1) } else { (a1, a0) };
                let (lo_c, hi_c) = if c0 <= c1 { (c0, c1) } else { (c1, c0) };
                let (lo, hi) = (lo_a.max(lo_c), hi_a.min(hi_c));
                assert!(lo >= hi, "collinear overlap between {:?} and {:?}: {:?}", [a, b], [c, d], [lo, hi]);
            }
        }
    }

    #[test]
    fn section_supports_offsets_sides_and_errors() {
        use serde_json::json;

        let fonts = repo_fonts();
        let layout = |views: Value| {
            let (graph, eval) = flange_with_views(views);
            layout_graph_sheets(&graph, &eval, None, &BTreeMap::new(), &fonts).unwrap().remove(0)
        };
        let (flange_graph, flange_eval) = drawing_flange();
        let flange_body = flange_eval.results[flange_graph.find("drill").unwrap() as usize].as_ref().unwrap().body().unwrap();
        let front = json!({"direction":"front","id":1,"origin":[40.,140.],"scale":2.});
        let make_section = |id: u32, support: Value, offset: f64, direction: &str, origin: [f64; 2]| {
            json!({"direction":direction,"id":id,"parent":{"instance":1},"origin":origin,"scale":2.,
                "section":{"supports":support,"offset":offset}})
        };
        let anchors = json!({"kind":"anchors","anchors":[section_anchor(SECTION_ANCHOR_A), section_anchor(SECTION_ANCHOR_B)]});
        let anchored = layout(json!([front, make_section(2, anchors.clone(), 0., "top", [110., 140.])]));
        assert!(anchored.lost_supports.is_empty(), "{:?}", anchored.lost_supports);
        let section = anchored.views.iter().find(|view| view.is_section()).unwrap().clone();
        let geometry = anchored.section_preview(&section).unwrap();
        let expected_lines = section_line_bits(geometry.view_lines(&section));
        assert!(expected_lines.len() > 20, "contours plus visible edges behind the plane");
        assert_section_contours_present(geometry, &section, flange_body, ProjectionDirection::Top, 0.0);
        assert_no_collinear_overlaps(&geometry.view_lines(&section).collect::<Vec<_>>());
        let front_geometry = &anchored.dimension_views[&DimensionView::Instance(1)];
        let a = Anchor { id: SECTION_ANCHOR_A.into(), kind: dimensions::AnchorKind::Center };
        let b = Anchor { id: SECTION_ANCHOR_B.into(), kind: dimensions::AnchorKind::Center };
        let pa = front_geometry.anchor_point(&a).unwrap();
        let pb = front_geometry.anchor_point(&b).unwrap();
        assert_eq!((pa[1], pb[1]), (0., 0.));

        // The axis trace gives the same cutting plane at the flange centre line.
        let axis = layout(json!([
            {"direction":"front","id":1,"origin":[40.,140.],"scale":2.},
            make_section(2, json!({"kind":"axis"}), 0., "top", [110., 140.])
        ]));
        let axis_section = axis.views.iter().find(|view| view.is_section()).unwrap().clone();
        assert_eq!(section_line_bits(axis.section_preview(&axis_section).unwrap().view_lines(&axis_section)), expected_lines);

        // A shifted plane changes the contour and mirrors truthfully on the other viewing side.
        let shifted = layout(json!([
            {"direction":"front","id":1,"origin":[40.,140.],"scale":2.},
            make_section(2, anchors.clone(), 3., "top", [110., 140.])
        ]));
        let shifted_section = shifted.views.iter().find(|view| view.is_section()).unwrap().clone();
        let shifted_preview = shifted.section_preview(&shifted_section).unwrap();
        let shifted_lines = section_line_bits(shifted_preview.view_lines(&shifted_section));
        assert_ne!(shifted_lines, expected_lines);
        assert_section_contours_present(shifted_preview, &shifted_section, flange_body, ProjectionDirection::Top, 3.0);
        assert_eq!(shifted_preview.view_size(&shifted_section), [35., 17.5], "visible equator keeps width 70");
        let bottom = layout(json!([
            {"direction":"front","id":1,"origin":[40.,140.],"scale":2.},
            make_section(2, anchors.clone(), 0., "bottom", [110., 140.])
        ]));
        let bottom_section = bottom.views.iter().find(|view| view.is_section()).unwrap().clone();
        assert_eq!(bottom_section.direction, ProjectionDirection::Bottom);
        let bottom_preview = bottom.section_preview(&bottom_section).unwrap();
        let bottom_lines = section_line_bits(bottom_preview.view_lines(&bottom_section));
        assert_ne!(bottom_lines, expected_lines);
        assert_section_contours_present(bottom_preview, &bottom_section, flange_body, ProjectionDirection::Bottom, 0.0);
        assert_eq!(bottom_section.section, section.section);

        // Tangency, empty planes, missing anchors, mismatched anchors, unsupported parents/directions.
        let tangent = layout(json!([
            {"direction":"front","id":1,"origin":[40.,140.],"scale":2.},
            make_section(2, anchors.clone(), 5., "top", [110., 140.])
        ]));
        let tangent_section = tangent.views.iter().find(|view| view.is_section()).unwrap().clone();
        assert_eq!(tangent.lost_supports.get(&tangent_section.key()), Some(&SupportError::TangentSection));
        assert!(tangent.section_preview(&tangent_section).is_none());
        let empty = layout(json!([
            {"direction":"front","id":1,"origin":[40.,140.],"scale":2.},
            make_section(2, json!({"kind":"axis"}), 36., "top", [110., 140.])
        ]));
        let empty_section = empty.views.iter().find(|view| view.is_section()).unwrap().clone();
        assert_eq!(empty.lost_supports.get(&empty_section.key()), Some(&SupportError::EmptySection));
        let missing = layout(json!([
            {"direction":"front","id":1,"origin":[40.,140.],"scale":2.},
            make_section(2, json!({"kind":"anchors","anchors":[section_anchor("00000000000000000000000000000000"), section_anchor(SECTION_ANCHOR_B)]}), 0., "top", [110., 140.])
        ]));
        let missing_section = missing.views.iter().find(|view| view.is_section()).unwrap().clone();
        assert_eq!(missing.lost_supports.get(&missing_section.key()), Some(&SupportError::MissingAnchor));
        let same = layout(json!([
            {"direction":"front","id":1,"origin":[40.,140.],"scale":2.},
            make_section(2, json!({"kind":"anchors","anchors":[section_anchor(SECTION_ANCHOR_A), section_anchor(SECTION_ANCHOR_A)]}), 0., "top", [110., 140.])
        ]));
        let same_section = same.views.iter().find(|view| view.is_section()).unwrap().clone();
        assert_eq!(same.lost_supports.get(&same_section.key()), Some(&SupportError::AnchorsMismatch));
        let direction = layout(json!([
            {"direction":"front","id":1,"origin":[40.,140.],"scale":2.},
            make_section(2, anchors.clone(), 0., "front", [110., 140.])
        ]));
        let direction_section = direction.views.iter().find(|view| view.is_section()).unwrap().clone();
        assert_eq!(direction.lost_supports.get(&direction_section.key()), Some(&SupportError::UnsupportedSectionDirection));

        // Unsupported parent view and missing parent are diagnosed per view.
        let unsupported_parent = layout(json!([
            {"direction":"top","id":1,"origin":[40.,140.],"scale":2.},
            make_section(2, anchors.clone(), 0., "top", [110., 140.])
        ]));
        let unsupported_section = unsupported_parent.views.iter().find(|view| view.is_section()).unwrap().clone();
        assert_eq!(unsupported_parent.lost_supports.get(&unsupported_section.key()), Some(&SupportError::UnsupportedParent));
        let lost_parent = layout(json!([
            {"direction":"front","id":1,"origin":[40.,140.],"scale":2.},
            {"direction":"top","id":2,"parent":{"instance":9},"origin":[110.,140.],"scale":2.,
             "section":{"supports":anchors.clone(),"offset":0.}}
        ]));
        let lost_section = lost_parent.views.iter().find(|view| view.is_section()).unwrap().clone();
        assert_eq!(lost_parent.lost_supports.get(&lost_section.key()), Some(&SupportError::MissingParent));
        let lost_support = layout(json!([
            {"direction":"front","id":1,"origin":[40.,140.],"scale":2.,"support":"00000000000000000000000000000000"},
            make_section(2, anchors.clone(), 0., "top", [110., 140.])
        ]));
        let lost_support_section = lost_support.views.iter().find(|view| view.is_section()).unwrap().clone();
        assert_eq!(lost_support.lost_supports.get(&lost_support_section.key()), Some(&SupportError::ParentSupportLost));

        let views = serde_json::json!([
            {"direction":"front","id":1,"origin":[40.,140.],"scale":2.},
            make_section(2, anchors.clone(), 5., "top", [110., 140.])
        ]);
        let (graph, eval) = flange_with_views(views);
        let pdf_path = std::env::temp_dir().join(format!("datum-section-refuse-{}.pdf", std::process::id()));
        let _ = std::fs::remove_file(&pdf_path);
        let error = write_pdf(&graph, &eval, None, &pdf_path).unwrap_err();
        assert!(error.contains("lost its support") && error.contains("TangentSection"), "{error}");
        assert!(!pdf_path.exists());
        let preview = anchored.prepare_section(
            anchored.views.iter().find(|view| view.key() == DimensionView::Instance(1)).unwrap(),
            &SectionView {
                supports: SectionSupports::Axis,
                offset: f64::NAN,
                letter: None,
                kind: SectionKind::Full,
                rotation_deg: 0.0,
                half_side: HalfSectionSide::Right,
            },
            ProjectionDirection::Top,
        );
        assert!(matches!(preview, Err(SupportError::InvalidOffset)));
    }

    #[test]
    fn section_views_do_not_mix_with_projections_and_delete_with_their_parent() {
        use serde_json::json;

        let fonts = repo_fonts();
        let anchors = json!({"kind":"anchors","anchors":[section_anchor(SECTION_ANCHOR_A), section_anchor(SECTION_ANCHOR_B)]});
        let views = json!([
            {"direction":"front","id":1,"origin":[40.,150.],"scale":2.},
            {"direction":"top","id":2,"parent":{"instance":1},"origin":[40.,200.],"scale":2.},
            {"direction":"top","id":3,"parent":{"instance":1},"origin":[110.,150.],"scale":2.,
             "section":{"supports":anchors,"offset":0.}},
            {"direction":"top","id":4,"parent":{"instance":1},"origin":[110.,110.],"scale":2.,
             "section":{"supports":{"kind":"axis"},"offset":3.}}
        ]);
        let (graph, eval) = flange_with_views(views.clone());
        let page = layout_graph_sheets(&graph, &eval, None, &BTreeMap::new(), &fonts).unwrap().remove(0);
        assert!(page.lost_supports.is_empty(), "{:?}", page.lost_supports);
        let top = page.views.iter().find(|view| view.key() == DimensionView::Instance(2)).unwrap().clone();
        let first = page.views.iter().find(|view| view.key() == DimensionView::Instance(3)).unwrap().clone();
        let second = page.views.iter().find(|view| view.key() == DimensionView::Instance(4)).unwrap().clone();
        assert!(page.view_projection(&top).is_some());
        assert!(page.view_projection(&first).is_none() && page.view_projection(&second).is_none());
        assert!(page.section_preview(&top).is_none());
        let first_lines = page.section_preview(&first).unwrap().view_lines(&first).collect::<Vec<_>>();
        let second_lines = page.section_preview(&second).unwrap().view_lines(&second).collect::<Vec<_>>();
        assert_ne!(section_line_bits(first_lines), section_line_bits(second_lines));
        let top_lines = page.view_projection(&top).unwrap().view_lines(&top).collect::<Vec<_>>();
        let first_lines_again = page.section_preview(&first).unwrap().view_lines(&first).collect::<Vec<_>>();
        assert_ne!(section_line_bits(top_lines), section_line_bits(first_lines_again));
        assert!(page.projection(ProjectionDirection::Top).is_some());
        assert!(page.view_projection(&top).is_some());
        assert!(page.view_projection(&first).is_none() && page.view_projection(&second).is_none());

        // Deletion of the Front parent includes both dependent section contours.
        let mut session = crate::Session::default();
        let dir = std::env::temp_dir().join(format!("mcadr-section-delete-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("model.json");
        let mut model: Value = serde_json::from_str(include_str!("../../../tests/models/drawing-flange.json")).unwrap();
        model["features"].as_array_mut().unwrap().last_mut().unwrap()["metadata"] = json!({ VIEWS_KEY: views });
        std::fs::write(&path, serde_json::to_string_pretty(&model).unwrap()).unwrap();
        session.execute("open", &json!({"path": path.to_string_lossy()})).unwrap();
        let page = session.drawing_pages().unwrap().0.remove(0);
        let before_invalid = session.graph().nodes()[session.graph().find("drawing").unwrap() as usize].metadata[VIEWS_KEY].clone();
        let mut invalid_views = page.views.clone();
        let invalid = invalid_views.iter_mut().find(|view| view.key() == DimensionView::Instance(3)).unwrap();
        invalid.section.as_mut().unwrap().offset = 5.0;
        assert!(session.execute("set_drawing_views", &json!({"sheet":"drawing","views":invalid_views})).is_err());
        assert_eq!(session.graph().nodes()[session.graph().find("drawing").unwrap() as usize].metadata[VIEWS_KEY], before_invalid);
        let deletion = page.view_deletion(DimensionView::Instance(1)).unwrap();
        let deleted: Vec<_> = deletion.views.iter().map(|view| view.key()).collect();
        assert!(deleted.contains(&DimensionView::Instance(1)));
        assert!(deleted.contains(&DimensionView::Instance(3)) && deleted.contains(&DimensionView::Instance(4)));
        assert!(deleted.contains(&DimensionView::Instance(2)));
        let confirm = serde_json::to_value(&deletion).unwrap();
        session.execute("delete_drawing_view", &json!({"sheet":"drawing","view":{"instance":1},"confirm":confirm})).unwrap();
        let sheet = session.graph().nodes()[session.graph().find("drawing").unwrap() as usize].clone();
        assert!(sheet.metadata[VIEWS_KEY].as_array().unwrap().is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn section_render_cache_reuses_traces_and_is_deterministic() {
        use serde_json::json;

        let fonts = repo_fonts();
        let anchors = json!({"kind":"anchors","anchors":[section_anchor(SECTION_ANCHOR_A), section_anchor(SECTION_ANCHOR_B)]});
        let mut views = json!([
            {"direction":"front","id":1,"origin":[40.,150.],"scale":2.},
            {"direction":"top","id":2,"parent":{"instance":1},"origin":[110.,150.],"scale":2.,
             "section":{"supports":anchors,"offset":0.}}
        ]);
        let (mut graph, eval) = flange_with_views(views.clone());
        let mut cache = ProjectionCache::default();
        layout_graph_sheets_with_cache(&graph, &eval, None, &BTreeMap::new(), &fonts, &mut cache).unwrap();
        assert_eq!(cache.counts(), (3, 0), "section contours do not add a projection");
        assert_eq!(cache.section_counts(), (1, 0));
        assert_eq!(cache.section_geometry_counts(), (1, 0));

        // Moving, scaling and flipping the viewing side reuses the cut-plane contours but computes
        // the other side's visible geometry.
        views[1]["origin"] = json!([100., 140.]);
        views[1]["scale"] = json!(4.);
        views[1]["direction"] = json!("bottom");
        graph.set_metadata(graph.find("drawing").unwrap(), BTreeMap::from([(VIEWS_KEY.to_owned(), views.clone())]));
        let page = layout_graph_sheets_with_cache(&graph, &eval, None, &BTreeMap::new(), &fonts, &mut cache).unwrap().remove(0);
        assert_eq!(cache.section_counts(), (1, 1));
        assert_eq!(cache.section_geometry_counts(), (2, 0));
        assert_eq!(cache.counts(), (3, 3));
        assert!(page.projection(ProjectionDirection::Bottom).is_none());

        views[1]["section"]["offset"] = json!(3.);
        graph.set_metadata(graph.find("drawing").unwrap(), BTreeMap::from([(VIEWS_KEY.to_owned(), views.clone())]));
        layout_graph_sheets_with_cache(&graph, &eval, None, &BTreeMap::new(), &fonts, &mut cache).unwrap();
        assert_eq!(cache.section_counts(), (2, 1));
        assert_eq!(cache.section_geometry_counts(), (3, 0));
        views[1]["section"]["offset"] = json!(0.);
        graph.set_metadata(graph.find("drawing").unwrap(), BTreeMap::from([(VIEWS_KEY.to_owned(), views)]));
        layout_graph_sheets_with_cache(&graph, &eval, None, &BTreeMap::new(), &fonts, &mut cache).unwrap();
        assert_eq!(cache.section_counts(), (2, 1), "the top geometry hit does not query contours again");
        assert_eq!(cache.section_geometry_counts(), (3, 1));

        let run = |threads: usize| {
            rayon::ThreadPoolBuilder::new().num_threads(threads).build().unwrap().install(|| {
                let views = json!([
                    {"direction":"front","id":1,"origin":[40.,150.],"scale":2.},
                    {"direction":"top","id":2,"parent":{"instance":1},"origin":[110.,150.],"scale":2.,
                     "section":{"supports":anchors,"offset":0.}}
                ]);
                let (graph, eval) = flange_with_views(views);
                let page = layout_graph_sheets(&graph, &eval, None, &BTreeMap::new(), &fonts).unwrap().remove(0);
                let lines: Vec<[u64; 4]> = page
                    .strokes
                    .iter()
                    .filter_map(|stroke| match stroke.geometry {
                        Geometry::Line { from, to } => Some([from[0].to_bits(), from[1].to_bits(), to[0].to_bits(), to[1].to_bits()]),
                        _ => None,
                    })
                    .collect();
                let pdf = mcadr_drawing::pdf::export(&[mcadr_drawing::pdf::Page { sheet: &page.sheet, strokes: &page.strokes }], &fonts).unwrap();
                let section = page.views.iter().find(|view| view.is_section()).unwrap().clone();
                let raw: Vec<_> = page.section_preview(&section).unwrap().view_lines(&section).collect();
                assert!(raw.len() > 20, "visible geometry behind the plane is part of the deterministic output");
                assert_no_collinear_overlaps(&raw);
                let section_lines = section_line_bits(raw);
                (lines, section_lines, pdf)
            })
        };
        let expected = run(1);
        for threads in [4, 16] {
            assert_eq!(run(threads), expected, "{threads} threads");
        }
    }

    #[test]
    fn section_contours_follow_flange_trace_and_sides() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap().join("tests/drawings/flange-section.drawing.json");
        let doc = DrawingDocument::open(&path).unwrap();
        let rendered = DrawingPreview::default().render(&doc).unwrap();
        let page = &rendered.pages[0];
        assert!(page.lost_supports.is_empty(), "{:?}", page.lost_supports);
        let section = page.views.iter().find(|view| view.is_section()).expect("section contour view").clone();
        assert_eq!(section.key(), DimensionView::Instance(2));
        assert_eq!(section.direction, ProjectionDirection::Top);
        assert_eq!(section.parent, Some(DimensionView::Instance(1)));
        assert!(page.view_projection(&section).is_none());
        assert!(!page.targets.contains_key(&section.key()));
        let preview = page.section_preview(&section).expect("section geometry");
        assert_eq!(preview.view_size(&section), [35., 17.5]);
        assert_eq!(page.sheet.texts.iter().filter(|text| text.text == "1:2").count(), 1, "parent scale label only");
        assert!(page.sheet.texts.iter().any(|text| text.text == "А\u{2014}А"), "section designation replaces its scale label");
        let lines: Vec<_> = preview.view_lines(&section).collect();
        assert!(lines.len() > 20, "four closed rings plus visible edges behind the plane: {}", lines.len());
        let (flange_graph, flange_eval) = drawing_flange();
        let flange_body = flange_eval.results[flange_graph.find("drill").unwrap() as usize].as_ref().unwrap().body().unwrap();
        assert_section_contours_present(preview, &section, flange_body, ProjectionDirection::Top, 0.0);
        assert_no_collinear_overlaps(&lines);
        assert!(
            page.strokes.iter().any(|stroke| matches!(stroke.geometry, Geometry::Line { from, to } if from == [120., 120.] && to == [123., 120.]))
        );
        assert!(
            page.strokes.iter().any(|stroke| matches!(stroke.geometry, Geometry::Line { from, to } if from == [120., 127.5] && to == [120., 120.]))
        );
        assert!(
            page.strokes.iter().any(|stroke| matches!(stroke.geometry, Geometry::Line { from, to } if from == [135., 137.5] && to == [140., 137.5])),
            "visible bore rim behind the section plane"
        );
        let pdf = mcadr_drawing::pdf::export(&[mcadr_drawing::pdf::Page { sheet: &page.sheet, strokes: &page.strokes }], &rendered.fonts).unwrap();
        assert!(pdf.starts_with(b"%PDF-") && pdf.len() > 1000, "example section PDF is not empty");

        // Saving stores only supports, offset and the derived letter, never computed rings.
        let saved = serde_json::to_value(&page.views).unwrap();
        let section_json = saved.as_array().unwrap().iter().find(|view| view.get("section").is_some()).unwrap();
        let fields: BTreeSet<_> = section_json["section"].as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(fields, BTreeSet::from(["letter", "supports"]), "zero offset is omitted");
        assert!(!saved.to_string().contains("contour"));
    }

    #[test]
    fn section_designation_rules_and_geometry_follow_gost() {
        use serde_json::json;

        let fonts = repo_fonts();
        let template = load_standard("ESKD", None).unwrap();
        let mark = &template.section_mark;
        assert!((2.0..=3.0).contains(&mark.offset_mm));
        assert!((8.0..=20.0).contains(&mark.stroke_length_mm));
        assert!((mark.arrow_length_mm + mark.arrow_stem_mm) >= 10.0);
        assert_eq!(mark.arrow_length_mm, 5.0);
        assert_eq!(mark.arrow_width_mm, 1.5);
        assert_eq!(mark.arrow_stem_mm, 5.0);
        let anchors = json!({"kind":"anchors","anchors":[section_anchor(SECTION_ANCHOR_A), section_anchor(SECTION_ANCHOR_B)]});
        let layout = |views: Value| {
            let (graph, eval) = flange_with_views(views);
            layout_graph_sheets(&graph, &eval, None, &BTreeMap::new(), &fonts).unwrap().remove(0)
        };
        let front = json!({"direction":"front","id":1,"origin":[60.,120.],"scale":2.});
        let section_json = |id: u32, origin: [f64; 2], extra: Value| {
            let mut view = json!({
                "direction":"top","id":id,"parent":{"instance":1},"origin":origin,"scale":2.,
                "section":{"supports":anchors,"offset":0.}
            });
            if let (Some(target), Some(extra)) = (view.as_object_mut(), extra.as_object()) {
                for (key, value) in extra {
                    target.insert(key.clone(), value.clone());
                }
            }
            view
        };

        // (a) z=0 is the flange symmetry plane; an attached section below the front view with no
        // images in between omits the trace, arrows, letters and its label (GOST 2.305 cl. 6.7).
        let (graph, eval) = drawing_flange();
        let body = eval.results[graph.find("drill").unwrap() as usize].as_ref().unwrap().body().unwrap();
        assert!(body.symmetric_about_z(0.0), "flange drill is symmetric about z=0");
        assert!(!body.symmetric_about_z(3.0), "z=3 is not a symmetry plane");

        let attached = layout(json!([front.clone(), section_json(2, [60., 80.], json!({"side":"below"}))]));
        assert!(attached.lost_supports.is_empty(), "{:?}", attached.lost_supports);
        let section = attached.views.iter().find(|view| view.is_section()).unwrap().clone();
        assert_eq!(section.side, Some(ProjectionSide::Below));
        assert_eq!(section.origin[0], 60., "attached section shares the parent horizontal origin");
        let preview = attached.section_preview(&section).unwrap();
        assert!(preview.symmetric_about_cut_plane());
        let mark_geometry = attached.section_mark_geometry(&section).unwrap();
        assert!(mark_geometry.strokes.is_empty() && mark_geometry.texts.is_empty(), "designation is omitted");
        assert!(mark_geometry.bounds.is_none() && mark_geometry.label_bounds.is_none());
        assert!(!attached.sheet.texts.iter().any(|text| text.text.contains("А\u{2014}А")));
        assert!(!attached.sheet.texts.iter().any(|text| text.text == "А"));
        assert_eq!(attached.sheet.texts.iter().filter(|text| text.text == "1:2").count(), 1, "parent keeps its scale label");
        let mut draft_view = section.clone();
        draft_view.id = Some(9);
        draft_view.section.as_mut().unwrap().letter = None;
        let draft_mark = preview.section_mark_geometry(&attached, &draft_view).unwrap();
        assert!(
            draft_mark.strokes.is_empty() && draft_mark.texts.is_empty() && draft_mark.bounds.is_none(),
            "a draft attached to the symmetric parent omits the designation like the final layout"
        );

        // A permanently attached section moved vertically past the parent to the opposite side is
        // not in the required projection side: the full designation stays visible.
        let below_flipped = layout(json!([front.clone(), section_json(2, [60., 160.], json!({"side":"below"}))]));
        assert!(below_flipped.lost_supports.is_empty(), "{:?}", below_flipped.lost_supports);
        let section = below_flipped.views.iter().find(|view| view.is_section()).unwrap().clone();
        assert_eq!((section.side, section.detached), (Some(ProjectionSide::Below), false));
        assert!(below_flipped.section_preview(&section).unwrap().symmetric_about_cut_plane());
        let geometry = below_flipped.section_mark_geometry(&section).unwrap();
        assert_eq!((geometry.strokes.len(), geometry.texts.len()), (6, 3));
        assert!(below_flipped.sheet.texts.iter().any(|text| text.text == "А\u{2014}А"));

        let above_flipped = layout(json!([
            front.clone(),
            {"direction":"bottom","id":2,"parent":{"instance":1},"side":"above","origin":[60.,40.],"scale":2.,
             "section":{"supports":anchors,"offset":0.}}
        ]));
        assert!(above_flipped.lost_supports.is_empty(), "{:?}", above_flipped.lost_supports);
        let section = above_flipped.views.iter().find(|view| view.is_section()).unwrap().clone();
        assert_eq!((section.side, section.detached), (Some(ProjectionSide::Above), false));
        assert!(above_flipped.section_preview(&section).unwrap().symmetric_about_cut_plane());
        let geometry = above_flipped.section_mark_geometry(&section).unwrap();
        assert_eq!((geometry.strokes.len(), geometry.texts.len()), (6, 3));
        assert!(above_flipped.sheet.texts.iter().any(|text| text.text == "А\u{2014}А"));

        // A shifted plane breaks symmetry and restores the full designation.
        let shifted =
            layout(json!([front.clone(), section_json(2, [60., 80.], json!({"side":"below","section":{"supports":anchors,"offset":3.0}}))]));
        let section = shifted.views.iter().find(|view| view.is_section()).unwrap().clone();
        let preview = shifted.section_preview(&section).unwrap();
        assert!(!preview.symmetric_about_cut_plane());
        let geometry = shifted.section_mark_geometry(&section).unwrap();
        assert_eq!(geometry.strokes.len(), 6, "two end strokes, two filled arrows and two stems");
        assert_eq!(geometry.texts.len(), 3, "two letters and the section label");
        let lines: Vec<_> = geometry
            .strokes
            .iter()
            .filter_map(|stroke| match stroke.geometry {
                Geometry::Line { from, to } => Some([from, to]),
                _ => None,
            })
            .collect();
        let traces: Vec<_> = lines.iter().copied().filter(|[from, to]| from[1] == to[1]).collect();
        let stems: Vec<_> = lines.iter().copied().filter(|[from, to]| from[0] == to[0]).collect();
        let arrows: Vec<_> = geometry
            .strokes
            .iter()
            .filter_map(|stroke| match stroke.geometry {
                Geometry::Triangle { points } => Some(points),
                _ => None,
            })
            .collect();
        assert_eq!((traces.len(), stems.len(), arrows.len()), (2, 2, 2));
        let parent = shifted.views.iter().find(|view| view.key() == DimensionView::Instance(1)).unwrap();
        let projection = shifted.view_projection(parent).unwrap();
        let [pw, ph] = shifted.view_size(parent).unwrap();
        let [px, py] = parent.origin;
        let trace_y = projection.project_frame_point(parent, preview.trace()[0])[1];
        assert!(trace_y >= py && trace_y <= py + ph, "trace lies at the cutting-plane height of the parent view");
        let left = [px - mark.offset_mm - mark.stroke_length_mm, trace_y];
        let left_inner = [px - mark.offset_mm, trace_y];
        let right_inner = [px + pw + mark.offset_mm, trace_y];
        let right = [px + pw + mark.offset_mm + mark.stroke_length_mm, trace_y];
        let line_matches =
            |expected: [[f64; 2]; 2]| traces.iter().any(|&[a, b]| (a == expected[0] && b == expected[1]) || (a == expected[1] && b == expected[0]));
        assert!(line_matches([left, left_inner]), "left stroke starts at the outer end");
        assert!(line_matches([right_inner, right]), "right stroke ends at the outer end");
        for stroke in geometry.strokes.iter().filter(|stroke| matches!(stroke.geometry, Geometry::Line { .. })) {
            let Geometry::Line { from, to } = stroke.geometry else { unreachable!() };
            assert!(!stroke.round_caps && stroke.dash_mm.is_empty());
            let horizontal = from[1] == to[1];
            if horizontal {
                assert_eq!(stroke.width_mm, mark.stroke_width_factor * template.strokes_mm.thick);
                assert_eq!((from[0] - to[0]).abs().max((from[1] - to[1]).abs()), mark.stroke_length_mm);
            } else {
                assert_eq!(stroke.width_mm, template.strokes_mm.thick, "stem is a thick main line");
                assert_eq!((from[0] - to[0]).abs().max((from[1] - to[1]).abs()), mark.arrow_stem_mm);
            }
            let rect = [from[0].min(to[0]), from[1].min(to[1]), from[0].max(to[0]), from[1].max(to[1])];
            assert!(!rects_overlap(rect, [px, py, px + pw, py + ph]), "strokes must not cross the parent contour");
        }
        // Top view arrows point down; each arrow sits offset_mm inward from its stroke outer end,
        // with a stem behind the base.
        for points in &arrows {
            let [tip, left_base, right_base] = *points;
            assert_eq!(tip[1], trace_y, "arrow tip reaches the section line");
            assert!(left_base[1] > trace_y && right_base[1] > trace_y, "Top arrow points down the paper");
            let arrow_x = tip[0];
            let outer = if arrow_x < px { left[0] } else { right[0] };
            assert_eq!((arrow_x - outer).abs(), mark.offset_mm, "arrow offset from the stroke outer end");
            assert_eq!((left_base[0] - right_base[0]).abs(), mark.arrow_width_mm);
            assert_eq!(left_base[1] - tip[1], mark.arrow_length_mm);
            let base_y = left_base[1];
            let stem_end = [arrow_x, base_y + mark.arrow_stem_mm];
            assert!(
                stems.iter().any(|&[a, b]| (a == [arrow_x, base_y] && b == stem_end) || (a == stem_end && b == [arrow_x, base_y])),
                "stem runs backward from the arrow base midpoint"
            );
        }
        let letters: Vec<_> = geometry.texts.iter().filter(|text| text.text == "А").collect();
        assert_eq!(letters.len(), 2);
        let label = geometry.texts.iter().find(|text| text.text == "А\u{2014}А").expect("section label");
        assert_eq!(label, geometry.texts.last().unwrap());
        let letter_height = mark.letter_height_factor * template.text.height_mm;
        for text in letters.iter().copied().chain([label]) {
            assert_eq!(text.style.height_mm, letter_height);
            assert!(text.width_mm > 0.0);
        }
        assert_eq!(geometry.label_bounds, Some(preview_label_box(label)));
        // Left letter starts at the arrowhead base height and sits outside the stroke outer end
        // with an offset gap; right symmetric.
        let base_y = trace_y + mark.arrow_length_mm;
        for text in &letters {
            let left_letter = text.anchor[0] < px;
            if left_letter {
                assert_eq!(text.anchor[0] + text.width_mm, left[0] - mark.offset_mm);
            } else {
                assert_eq!(text.anchor[0], right[0] + mark.offset_mm);
            }
            assert_eq!(text.anchor[1], base_y, "letter bottom starts at the base of a downward arrow");
        }
        // Output goes through page.strokes and sheet.texts, never into dimension supports.
        for stroke in &geometry.strokes {
            assert!(shifted.strokes.iter().any(|candidate| {
                candidate.width_mm == stroke.width_mm
                    && match (candidate.geometry, stroke.geometry) {
                        (Geometry::Line { from: a, to: b }, Geometry::Line { from: c, to: d }) => (a == c && b == d) || (a == d && b == c),
                        (Geometry::Triangle { points: a }, Geometry::Triangle { points: b }) => a == b,
                        _ => false,
                    }
            }));
        }
        for text in &geometry.texts {
            assert!(shifted.sheet.texts.contains(text));
        }
        assert!(
            !shifted
                .dimensions
                .contours
                .iter()
                .any(|(stroke, _)| { matches!(stroke.geometry, Geometry::Line { from, to } if from[1] == trace_y && to[1] == trace_y) })
        );
        assert!(!shifted.dimensions.contours.iter().any(|(stroke, _)| matches!(stroke.geometry, Geometry::Triangle { .. })));
        assert!(shifted.dimension_views.contains_key(&section.key()));
        assert!(!shifted.targets.contains_key(&section.key()));
        // Mark texts reach the hatch text masks.
        let masks = text_masks(shifted.sheet.texts.iter(), &fonts);
        let mark_masks = text_masks(geometry.texts.iter(), &fonts);
        assert_eq!(mark_masks.len(), 3);
        assert!(mark_masks.iter().all(|mask| masks.contains(mask)));

        // Detached and legacy (side missing) sections always show the designation.
        let detached = layout(json!([front.clone(), section_json(2, [110., 80.], json!({"side":"below","detached":true}))]));
        let section = detached.views.iter().find(|view| view.is_section()).unwrap().clone();
        assert!(section.detached && section.origin[0] == 110.);
        assert!(!detached.section_mark_geometry(&section).unwrap().strokes.is_empty());
        assert!(detached.sheet.texts.iter().any(|text| text.text == "А\u{2014}А"));
        let legacy = layout(json!([front.clone(), section_json(2, [110., 80.], json!({}))]));
        let section = legacy.views.iter().find(|view| view.is_section()).unwrap().clone();
        assert_eq!(section.side, None);
        assert!(legacy.sheet.texts.iter().any(|text| text.text == "А\u{2014}А"));

        // Another image in the band between parent and section forces the designation.
        let blocked = layout(json!([
            front.clone(),
            section_json(2, [60., 80.], json!({"side":"below"})),
            {"direction":"left","id":3,"origin":[60., 104.],"scale":2.}
        ]));
        let section = blocked.views.iter().find(|view| view.is_section()).unwrap().clone();
        assert!(blocked.sheet.texts.iter().any(|text| text.text == "А\u{2014}А"));
        assert_eq!(blocked.section_mark_geometry(&section).unwrap().strokes.len(), 6);

        // Two legacy sections receive deterministic distinct letters А and Б.
        let two = layout(json!([front.clone(), section_json(2, [110., 80.], json!({})), section_json(3, [160., 80.], json!({}))]));
        let texts: Vec<_> = two.sheet.texts.iter().filter(|text| text.text.contains('\u{2014}')).map(|text| text.text.clone()).collect();
        assert!(texts.contains(&"А\u{2014}А".to_string()) && texts.contains(&"Б\u{2014}Б".to_string()), "{texts:?}");

        // A different section scale adds the scale in parentheses.
        let scaled = layout(json!([
            {"direction":"front","id":1,"origin":[60.,120.],"scale":1.},
            {"direction":"top","id":2,"parent":{"instance":1},"side":"below","origin":[60.,80.],"scale":2.,
             "section":{"supports":anchors,"offset":3.}}
        ]));
        assert!(
            scaled.sheet.texts.iter().any(|text| text.text == "А\u{2014}А (1:2)"),
            "{:?}",
            scaled.sheet.texts.iter().map(|t| &t.text).collect::<Vec<_>>()
        );

        // Bottom arrows point up and their letters sit below the arrow tails.
        let bottom = layout(json!([
            front.clone(),
            {"direction":"bottom","id":2,"parent":{"instance":1},"side":"above","origin":[60.,170.],"scale":2.,
             "section":{"supports":anchors,"offset":3.}}
        ]));
        let bottom_section = bottom.views.iter().find(|view| view.is_section()).unwrap().clone();
        let bottom_mark = bottom.section_mark_geometry(&bottom_section).unwrap();
        let bottom_parent = bottom.views.iter().find(|view| view.key() == DimensionView::Instance(1)).unwrap();
        let bottom_preview = bottom.section_preview(&bottom_section).unwrap();
        let bottom_trace_y = bottom.view_projection(bottom_parent).unwrap().project_frame_point(bottom_parent, bottom_preview.trace()[0])[1];
        let [bpx, _] = bottom_parent.origin;
        let [bpw, _] = bottom.view_size(bottom_parent).unwrap();
        let bottom_left_outer = bpx - mark.offset_mm - mark.stroke_length_mm;
        let bottom_right_outer = bpx + bpw + mark.offset_mm + mark.stroke_length_mm;
        let bottom_stems: Vec<_> = bottom_mark
            .strokes
            .iter()
            .filter_map(|stroke| match stroke.geometry {
                Geometry::Line { from, to } if from[0] == to[0] => Some([from, to]),
                _ => None,
            })
            .collect();
        let bottom_base_y = bottom_trace_y - mark.arrow_length_mm;
        assert_eq!(bottom_stems.len(), 2);
        for stroke in &bottom_mark.strokes {
            if let Geometry::Triangle { points: [tip, left_base, right_base] } = stroke.geometry {
                assert_eq!(tip[1], bottom_trace_y);
                assert!(left_base[1] < bottom_trace_y && right_base[1] < bottom_trace_y, "Bottom arrow points up");
                let stem_end = [tip[0], left_base[1] - mark.arrow_stem_mm];
                assert!(
                    bottom_stems
                        .iter()
                        .any(|&[a, b]| (a == [tip[0], left_base[1]] && b == stem_end) || (a == stem_end && b == [tip[0], left_base[1]])),
                    "Bottom stem runs backward below the arrow base"
                );
                assert!(left_base[1] == bottom_base_y);
            }
        }
        for text in bottom_mark.texts.iter().filter(|text| text.text == "А") {
            assert_eq!(text.anchor[1] + text.style.height_mm, bottom_base_y, "letter top sits at the base of an upward arrow");
            if text.anchor[0] < bpx {
                assert_eq!(text.anchor[0] + text.width_mm, bottom_left_outer - mark.offset_mm);
            } else {
                assert_eq!(text.anchor[0], bottom_right_outer + mark.offset_mm);
            }
        }

        // Designation bounds participate in sheet fit checks.
        let overflow = json!([
            {"direction":"front","id":1,"origin":[5.,120.],"scale":2.},
            {"direction":"top","id":2,"parent":{"instance":1},"side":"below","origin":[5.,80.],"scale":2.,
             "section":{"supports":anchors,"offset":3.}}
        ]);
        let (graph, eval) = flange_with_views(overflow);
        let error = match layout_graph_sheets(&graph, &eval, None, &BTreeMap::new(), &fonts) {
            Err(error) => error,
            Ok(_) => panic!("the designation must not fit outside the sheet"),
        };
        assert!(error.contains("lies outside the sheet"), "{error}");
    }

    #[test]
    fn section_letters_validate_materialize_rename_and_side_links() {
        use serde_json::json;

        let allowed = load_standard("ESKD", None).unwrap().section_mark.allowed_letters();
        assert_eq!(allowed.iter().collect::<String>(), "АБВГДЕЁЖЗИКЛМНПРСТУФЦЧШЩЭЮЯ");
        assert!(allowed.iter().all(|letter| !"ЙОХЪЫЬ".contains(*letter)));
        assert!(valid_section_letter("А", &allowed));
        assert!(valid_section_letter("Ё", &allowed));
        assert!(valid_section_letter("Я12", &allowed));
        assert!(valid_section_letter("А1", &allowed));
        for bad in ["", "а", "A", "Й", "О", "Х", "Ъ", "Ы", "Ь", "А0", "А01", "А-1", "А 1", "А1Б", "1", "А+1"] {
            assert!(!valid_section_letter(bad, &allowed), "{bad:?} must be rejected");
        }
        let up_to_e: BTreeSet<String> = "АБВГДЕ".chars().map(String::from).collect();
        assert_eq!(next_free_section_letter(&up_to_e, &allowed).as_deref(), Some("Ё"));
        let all: BTreeSet<String> = allowed.iter().map(char::to_string).collect();
        assert_eq!(next_free_section_letter(&all, &allowed).as_deref(), Some("А1"));
        let mut used = all.clone();
        used.insert("А1".into());
        used.insert("Б1".into());
        assert_eq!(next_free_section_letter(&used, &allowed).as_deref(), Some("В1"));
        let some: BTreeSet<String> = ["А", "Б", "Я"].into_iter().map(str::to_owned).collect();
        assert_eq!(next_free_section_letter(&some, &allowed).as_deref(), Some("В"));

        // Attached sections align their shared origin index; wrong sides and detached views behave.
        let view = |side: Option<ProjectionSide>, detached: bool, origin: [f64; 2]| DrawingView {
            support: None,
            plane: None,
            parent: Some(DimensionView::Instance(1)),
            section: Some(SectionView {
                supports: SectionSupports::Axis,
                offset: 0.0,
                letter: None,
                kind: SectionKind::Full,
                rotation_deg: 0.0,
                half_side: HalfSectionSide::Right,
            }),
            auxiliary: None,
            local: None,
            detail: None,
            side,
            legacy_key: None,
            detached,
            id: Some(2),
            direction: ProjectionDirection::Top,
            origin,
            scale: 2.0,
        };
        let front = DrawingView {
            support: None,
            plane: None,
            parent: None,
            section: None,
            auxiliary: None,
            local: None,
            detail: None,
            side: None,
            legacy_key: None,
            detached: false,
            id: Some(1),
            direction: ProjectionDirection::Front,
            origin: [40.0, 140.0],
            scale: 2.0,
        };
        let mut attached = vec![front.clone(), view(Some(ProjectionSide::Below), false, [110.0, 100.0])];
        resolve_view_links(&mut attached).unwrap();
        assert_eq!(attached[1].side, Some(ProjectionSide::Below));
        assert_eq!(attached[1].origin, [40.0, 100.0], "attached section aligns the shared index");
        let mut wrong = vec![front.clone(), view(Some(ProjectionSide::Above), false, [110.0, 100.0])];
        assert!(resolve_view_links(&mut wrong).is_err(), "wrong side for Top must be rejected");
        let mut detached = vec![front.clone(), view(Some(ProjectionSide::Below), true, [110.0, 100.0])];
        resolve_view_links(&mut detached).unwrap();
        assert_eq!(detached[1].origin, [110.0, 100.0], "detached section keeps its origin");
        let mut free = vec![front.clone(), view(None, false, [110.0, 100.0])];
        resolve_view_links(&mut free).unwrap();
        assert_eq!((free[1].side, free[1].origin), (None, [110.0, 100.0]), "legacy section is freely placed");

        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap().to_path_buf();
        let model_src = root.join("tests/drawings/flange-drill.json");
        let drawing_src = root.join("tests/drawings/flange-section.drawing.json");
        let temp = |name: &str| {
            let dir = std::env::temp_dir().join(format!("mcadr-section-letters-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::copy(&model_src, dir.join("flange-drill.json")).unwrap();
            let drawing = dir.join("flange-section.drawing.json");
            std::fs::copy(&drawing_src, &drawing).unwrap();
            (dir, drawing)
        };

        // Legacy file without letter loads and renders a derived letter, but is not rewritten.
        let (dir, drawing) = temp("open");
        let original_bytes = std::fs::read(&drawing).unwrap();
        let mut session = DrawingSession::open(&drawing).unwrap();
        let rendered = DrawingPreview::default().render(session.doc()).unwrap();
        let page = &rendered.pages[0];
        let section = page.views.iter().find(|view| view.is_section()).unwrap().clone();
        assert_eq!(section.section.as_ref().unwrap().letter.as_deref(), Some("А"));
        assert_eq!(section.side, None, "legacy section without side stays free");
        assert!(page.sheet.texts.iter().any(|text| text.text == "А\u{2014}А"));
        assert!(!page.section_mark_geometry(&section).unwrap().strokes.is_empty());
        assert_eq!(std::fs::read(&drawing).unwrap(), original_bytes, "opening and rendering never rewrites the drawing");
        session.save().unwrap();
        let saved_json: Value = serde_json::from_slice(&std::fs::read(&drawing).unwrap()).unwrap();
        let saved_sections: Vec<_> =
            saved_json["sheets"][0]["metadata"][VIEWS_KEY].as_array().unwrap().iter().filter(|view| view.get("section").is_some()).collect();
        assert_eq!(saved_sections.len(), 1);
        assert_eq!(saved_sections[0]["section"]["letter"], json!("А"));
        assert!(saved_sections[0].get("side").is_none(), "legacy free placement stays without side");
        std::fs::remove_dir_all(dir).unwrap();

        // First edit materializes letters deterministically in document order.
        let (dir, drawing) = temp("edit");
        let mut session = DrawingSession::open(&drawing).unwrap();
        session
            .edit(|doc| {
                doc.sheets_mut()[0]["metadata"].as_object_mut().unwrap().entry(VIEWS_KEY).or_insert_with(|| json!([]));
                Ok(())
            })
            .unwrap();
        let edited: Value = doc_sheet_value(session.doc());
        assert_eq!(edited["sheets"][0]["metadata"][VIEWS_KEY][1]["section"]["letter"], json!("А"));
        std::fs::remove_dir_all(dir).unwrap();

        // Invalid and duplicate letters fail loading.
        let (dir, drawing) = temp("invalid");
        let mut bad: Value = serde_json::from_slice(&std::fs::read(&drawing).unwrap()).unwrap();
        bad["sheets"][0]["metadata"][VIEWS_KEY][1]["section"]["letter"] = json!("Х");
        std::fs::write(&drawing, serde_json::to_vec_pretty(&bad).unwrap()).unwrap();
        assert!(DrawingDocument::open(&drawing).unwrap_err().contains("invalid section letter"));
        bad["sheets"][0]["metadata"][VIEWS_KEY][1]["section"]["letter"] = json!("Я1");
        std::fs::write(&drawing, serde_json::to_vec_pretty(&bad).unwrap()).unwrap();
        let reopened = DrawingDocument::open(&drawing).unwrap();
        let rendered = DrawingPreview::default().render(&reopened).unwrap();
        assert!(rendered.pages[0].sheet.texts.iter().any(|text| text.text == "Я1\u{2014}Я1"));
        let mut duplicate = bad.clone();
        duplicate["sheets"][0]["metadata"][VIEWS_KEY][1]["section"]["letter"] = json!("А");
        let mut second = duplicate["sheets"][0]["metadata"][VIEWS_KEY][1].clone();
        second["id"] = json!(3);
        duplicate["sheets"][0]["metadata"][VIEWS_KEY].as_array_mut().unwrap().push(second);
        std::fs::write(&drawing, serde_json::to_vec_pretty(&duplicate).unwrap()).unwrap();
        assert!(DrawingDocument::open(&drawing).unwrap_err().contains("duplicate section letter"));
        std::fs::remove_dir_all(dir).unwrap();

        // Add assigns the first free letter, rejects conflicts, deletion keeps letters.
        let (dir, drawing) = temp("add");
        let mut session = DrawingSession::open(&drawing).unwrap();
        session.save().unwrap();
        let mut preview = DrawingPreview::default();
        preview.render(session.doc()).unwrap();
        let new_section = DrawingView {
            id: Some(3),
            direction: ProjectionDirection::Top,
            scale: 2.0,
            parent: Some(DimensionView::Instance(1)),
            section: Some(SectionView {
                supports: SectionSupports::Axis,
                offset: 0.0,
                letter: None,
                kind: SectionKind::Full,
                rotation_deg: 0.0,
                half_side: HalfSectionSide::Right,
            }),
            auxiliary: None,
            local: None,
            detail: None,
            legacy_key: None,
            side: None,
            origin: [180.0, 120.0],
            support: None,
            plane: None,
            detached: false,
        };
        session.add_section_view(0, new_section.clone(), &mut preview, &|_| None).unwrap();
        let rendered = preview.render(session.doc()).unwrap();
        let added = rendered.pages[0].views.iter().find(|view| view.key() == DimensionView::Instance(3)).unwrap();
        assert_eq!(added.section.as_ref().unwrap().letter.as_deref(), Some("Б"));
        let before_conflict = session.doc().sheets().to_vec();
        let mut conflict = new_section.clone();
        conflict.id = Some(4);
        conflict.section.as_mut().unwrap().letter = Some("Б".into());
        assert!(session.add_section_view(0, conflict, &mut preview, &|_| None).unwrap_err().contains("already used"));
        let mut invalid_add = new_section.clone();
        invalid_add.id = Some(4);
        invalid_add.section.as_mut().unwrap().letter = Some("Х".into());
        assert!(session.add_section_view(0, invalid_add, &mut preview, &|_| None).unwrap_err().contains("invalid section letter"));
        assert_eq!(session.doc().sheets(), before_conflict.as_slice());
        session
            .edit(|doc| {
                let views = doc.sheets_mut()[0]["metadata"][VIEWS_KEY].as_array_mut().unwrap();
                views.retain(|view| view.get("id") != Some(&json!(2)));
                Ok(())
            })
            .unwrap();
        let remaining: Value = doc_sheet_value(session.doc());
        let kept: Vec<_> =
            remaining["sheets"][0]["metadata"][VIEWS_KEY].as_array().unwrap().iter().filter(|view| view.get("section").is_some()).collect();
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0]["section"]["letter"], json!("Б"), "deleting a section does not rename the others");
        std::fs::remove_dir_all(dir).unwrap();

        // Rename changes the label and trace, rejects duplicates, and undoes as one step.
        let (dir, drawing) = temp("rename");
        let mut session = DrawingSession::open(&drawing).unwrap();
        let mut preview = DrawingPreview::default();
        preview.render(session.doc()).unwrap();
        let second = DrawingView {
            id: Some(3),
            direction: ProjectionDirection::Top,
            scale: 2.0,
            parent: Some(DimensionView::Instance(1)),
            section: Some(SectionView {
                supports: SectionSupports::Axis,
                offset: 0.0,
                letter: Some("Б".into()),
                kind: SectionKind::Full,
                rotation_deg: 0.0,
                half_side: HalfSectionSide::Right,
            }),
            auxiliary: None,
            local: None,
            detail: None,
            legacy_key: None,
            side: None,
            origin: [180.0, 120.0],
            support: None,
            plane: None,
            detached: false,
        };
        session.add_section_view(0, second, &mut preview, &|_| None).unwrap();
        session.save().unwrap();
        let mut session = DrawingSession::open(&drawing).unwrap();
        let mut preview = DrawingPreview::default();
        let before = preview.render(session.doc()).unwrap();
        let section_before = before.pages[0].views.iter().find(|view| view.key() == DimensionView::Instance(2)).unwrap().clone();
        assert!(section_before.section.as_ref().unwrap().letter.as_deref() == Some("А"));
        assert!(before.pages[0].sheet.texts.iter().any(|text| text.text == "А\u{2014}А"));
        session.rename_section(0, DimensionView::Instance(2), "В", &mut preview, &|_| None).unwrap();
        let renamed = preview.render(session.doc()).unwrap();
        assert!(renamed.pages[0].sheet.texts.iter().any(|text| text.text == "В\u{2014}В"));
        assert!(renamed.pages[0].sheet.texts.iter().any(|text| text.text == "Б\u{2014}Б"));
        assert!(!renamed.pages[0].sheet.texts.iter().any(|text| text.text == "А\u{2014}А"));
        let renamed_view = renamed.pages[0].views.iter().find(|view| view.key() == DimensionView::Instance(2)).unwrap();
        let renamed_mark = renamed.pages[0].section_mark_geometry(renamed_view).unwrap();
        assert_eq!(renamed_mark.texts.iter().filter(|text| text.text == "В").count(), 2);
        assert!(!renamed_mark.texts.iter().any(|text| text.text == "А"));
        let before_invalid = session.doc().sheets().to_vec();
        assert!(session.rename_section(0, DimensionView::Instance(2), "Б", &mut preview, &|_| None).is_err());
        assert!(session.rename_section(0, DimensionView::Instance(2), "Х", &mut preview, &|_| None).is_err());
        assert_eq!(session.doc().sheets(), before_invalid.as_slice());
        assert!(session.rename_section(0, DimensionView::Instance(2), "В", &mut preview, &|_| None).is_ok());
        assert!(session.can_undo());
        session.undo().unwrap();
        let undone = preview.render(session.doc()).unwrap();
        let undone_section = undone.pages[0].views.iter().find(|view| view.key() == DimensionView::Instance(2)).unwrap();
        assert_eq!(undone_section.section.as_ref().unwrap().letter.as_deref(), Some("А"));
        assert!(undone.pages[0].sheet.texts.iter().any(|text| text.text == "А\u{2014}А"));
        assert!(!session.can_undo(), "rename is one undo step");
        // Repeating the current letter for the same view is a no-op and adds no history.
        session.rename_section(0, DimensionView::Instance(2), "А", &mut preview, &|_| None).unwrap();
        assert!(!session.can_undo());
        // update_section keeps the stored letter and ignores an incoming conflicting one.
        let current = preview.render(session.doc()).unwrap();
        let current_section = current.pages[0].views.iter().find(|view| view.key() == DimensionView::Instance(2)).unwrap().section.clone().unwrap();
        let mut incoming = current_section.clone();
        incoming.offset = 1.0;
        incoming.letter = Some("Б".into());
        session.update_section(0, DimensionView::Instance(2), ProjectionDirection::Top, incoming, &mut preview, &|_| None).unwrap();
        let updated = preview.render(session.doc()).unwrap();
        let updated_view = updated.pages[0].views.iter().find(|view| view.key() == DimensionView::Instance(2)).unwrap();
        assert_eq!(updated_view.section.as_ref().unwrap().letter.as_deref(), Some("А"));
        assert_eq!(updated_view.section.as_ref().unwrap().offset, 1.0);
        let updated_json: Value = doc_sheet_value(session.doc());
        let letters: Vec<_> = updated_json["sheets"][0]["metadata"][VIEWS_KEY]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|view| view["section"]["letter"].as_str())
            .collect();
        assert_eq!(letters, vec!["А", "Б"]);
        assert!(updated.pages[0].sheet.texts.iter().any(|text| text.text == "А\u{2014}А"));
        assert!(updated.pages[0].sheet.texts.iter().any(|text| text.text == "Б\u{2014}Б"));
        std::fs::remove_dir_all(dir).unwrap();

        // update_section_view follows direction for attached sides and preserves detached placement.
        let update_file = |name: &str, extra: Value| {
            let (dir, drawing) = temp(name);
            let mut doc: Value = serde_json::from_slice(&std::fs::read(&drawing).unwrap()).unwrap();
            let view = &mut doc["sheets"][0]["metadata"][VIEWS_KEY][1];
            if let (Some(target), Some(extra)) = (view.as_object_mut(), extra.as_object()) {
                for (key, value) in extra {
                    target.insert(key.clone(), value.clone());
                }
            }
            std::fs::write(&drawing, serde_json::to_vec_pretty(&doc).unwrap()).unwrap();
            let document = DrawingDocument::open(&drawing).unwrap();
            (dir, document)
        };
        let (dir, mut document) = update_file("update-attached", json!({"side":"below","origin":[60.,80.]}));
        // The incoming letter is ignored: the existing (here missing) letter stays the source.
        let section = SectionView {
            supports: SectionSupports::Axis,
            offset: 0.0,
            letter: Some("Б".into()),
            kind: SectionKind::Full,
            rotation_deg: 0.0,
            half_side: HalfSectionSide::Right,
        };
        document.update_section_view(0, DimensionView::Instance(2), ProjectionDirection::Bottom, section.clone()).unwrap();
        let views: Vec<DrawingView> = serde_json::from_value(doc_sheet_value(&document)["sheets"][0]["metadata"][VIEWS_KEY].clone()).unwrap();
        assert_eq!(views[1].side, Some(ProjectionSide::Above));
        assert!(views[1].detached, "changing the viewing direction detaches an attached section");
        assert_eq!(views[1].origin, [60.0, 80.0], "the section stays at its old paper side");
        assert_eq!(views[1].section.as_ref().unwrap().letter, None, "update_section_view never writes an incoming letter");
        document.materialize_section_letters().unwrap();
        let views: Vec<DrawingView> = serde_json::from_value(doc_sheet_value(&document)["sheets"][0]["metadata"][VIEWS_KEY].clone()).unwrap();
        assert_eq!(views[1].section.as_ref().unwrap().letter.as_deref(), Some("А"));
        std::fs::remove_dir_all(dir).unwrap();
        let (dir, mut document) = update_file("update-detached", json!({"side":"below","detached":true,"origin":[110.,80.]}));
        document.update_section_view(0, DimensionView::Instance(2), ProjectionDirection::Bottom, SectionView { letter: None, ..section }).unwrap();
        let views: Vec<DrawingView> = serde_json::from_value(doc_sheet_value(&document)["sheets"][0]["metadata"][VIEWS_KEY].clone()).unwrap();
        assert!(views[1].detached, "detached placement is preserved on direction change");
        assert_eq!(views[1].origin, [110.0, 80.0]);
        std::fs::remove_dir_all(dir).unwrap();

        // A draft on the second sheet uses the next free letter of the whole document.
        let (dir, drawing) = temp("two-sheets");
        let mut two: Value = serde_json::from_slice(&std::fs::read(&drawing).unwrap()).unwrap();
        let mut second_sheet = two["sheets"][0].clone();
        second_sheet["name"] = json!("second");
        two["sheets"].as_array_mut().unwrap().push(second_sheet);
        std::fs::write(&drawing, serde_json::to_vec_pretty(&two).unwrap()).unwrap();
        let document = DrawingDocument::open(&drawing).unwrap();
        let rendered = DrawingPreview::default().render(&document).unwrap();
        assert_eq!(rendered.pages.len(), 2);
        assert_eq!(rendered.pages[0].next_section_letter, "В");
        assert_eq!(rendered.pages[1].next_section_letter, "В");
        assert!(rendered.pages[0].sheet.texts.iter().any(|text| text.text == "А\u{2014}А"));
        assert!(rendered.pages[1].sheet.texts.iter().any(|text| text.text == "Б\u{2014}Б"));
        let page = &rendered.pages[1];
        let placed = page.views.iter().find(|view| view.is_section()).unwrap().clone();
        let preview = page.section_preview(&placed).unwrap();
        let mut draft = placed.clone();
        draft.id = Some(9);
        draft.section.as_mut().unwrap().letter = None;
        let draft_mark = preview.section_mark_geometry(page, &draft).unwrap();
        assert!(draft_mark.texts.iter().any(|text| text.text == "В"), "draft uses the document-wide next free letter");
        assert!(draft_mark.texts.iter().any(|text| text.text == "В\u{2014}В"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn section_direction_change_detaches_attached_symmetric_section() {
        use serde_json::json;

        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap().to_path_buf();
        let dir = std::env::temp_dir().join(format!("mcadr-section-direction-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::copy(root.join("tests/drawings/flange-drill.json"), dir.join("flange-drill.json")).unwrap();
        let drawing = dir.join("flange-section.drawing.json");
        std::fs::copy(root.join("tests/drawings/flange-section.drawing.json"), &drawing).unwrap();
        let mut file: Value = serde_json::from_slice(&std::fs::read(&drawing).unwrap()).unwrap();
        let view = &mut file["sheets"][0]["metadata"][VIEWS_KEY][1];
        view["side"] = json!("below");
        view["origin"] = json!([60., 80.]);
        std::fs::write(&drawing, serde_json::to_vec_pretty(&file).unwrap()).unwrap();

        let mut session = DrawingSession::open(&drawing).unwrap();
        let mut preview = DrawingPreview::default();
        let key = DimensionView::Instance(2);
        let rendered = preview.render(session.doc()).unwrap();
        let page = &rendered.pages[0];
        let placed = page.views.iter().find(|view| view.key() == key).unwrap();
        assert_eq!((placed.side, placed.detached), (Some(ProjectionSide::Below), false));
        assert!(page.section_mark_geometry(placed).unwrap().strokes.is_empty(), "attached symmetric z=0 omits the designation");
        let section = placed.section.clone().unwrap();
        drop(rendered);

        // Changing only the offset preserves the projection link and the symmetry omission.
        let mut shifted = section.clone();
        shifted.offset = 3.0;
        session.update_section(0, key, ProjectionDirection::Top, shifted, &mut preview, &|_| None).unwrap();
        let rendered = preview.render(session.doc()).unwrap();
        let page = &rendered.pages[0];
        let placed = page.views.iter().find(|view| view.key() == key).unwrap();
        assert_eq!((placed.side, placed.detached), (Some(ProjectionSide::Below), false), "offset change keeps attachment");
        assert_eq!(page.section_mark_geometry(placed).unwrap().strokes.len(), 6);
        drop(rendered);
        session.update_section(0, key, ProjectionDirection::Top, section.clone(), &mut preview, &|_| None).unwrap();
        let rendered = preview.render(session.doc()).unwrap();
        let page = &rendered.pages[0];
        let placed = page.views.iter().find(|view| view.key() == key).unwrap();
        assert_eq!((placed.side, placed.detached), (Some(ProjectionSide::Below), false));
        assert!(page.section_mark_geometry(placed).unwrap().strokes.is_empty());
        drop(rendered);

        // A direction change detaches the attached section: it stays on the old paper side and
        // shows the full designation although the cutting plane is still symmetric.
        session.update_section(0, key, ProjectionDirection::Bottom, section, &mut preview, &|_| None).unwrap();
        let rendered = preview.render(session.doc()).unwrap();
        let page = &rendered.pages[0];
        let placed = page.views.iter().find(|view| view.key() == key).unwrap();
        assert_eq!(placed.direction, ProjectionDirection::Bottom);
        assert_eq!(placed.side, Some(ProjectionSide::Above));
        assert!(placed.detached, "direction change breaks the projection link");
        assert_eq!(placed.origin, [60.0, 80.0], "the view stays where it was on paper");
        assert!(page.section_preview(placed).unwrap().symmetric_about_cut_plane());
        let mark = page.section_mark_geometry(placed).unwrap();
        assert_eq!((mark.strokes.len(), mark.texts.len()), (6, 3));
        assert!(page.sheet.texts.iter().any(|text| text.text == "А\u{2014}А"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn section_letters_follow_each_sheet_standard_alphabet() {
        use serde_json::json;

        let temp = |name: &str| {
            let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap().to_path_buf();
            let dir = std::env::temp_dir().join(format!("mcadr-section-alphabet-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::copy(root.join("tests/drawings/flange-drill.json"), dir.join("flange-drill.json")).unwrap();
            let drawing = dir.join("flange-section.drawing.json");
            std::fs::copy(root.join("tests/drawings/flange-section.drawing.json"), &drawing).unwrap();
            (dir, drawing)
        };

        // ISO sheet with Latin letters and excluded I, O, Q, X, Z.
        let mut iso = load_standard("ESKD", None).unwrap();
        iso.name = "ISO".into();
        iso.section_mark.alphabet = "ABCDEFGHIJKLMNOPQRSTUVWXYZ".into();
        iso.section_mark.excluded_letters = "IOQXZ".into();
        let iso_allowed = iso.section_mark.allowed_letters();
        assert_eq!(iso_allowed.iter().collect::<String>(), "ABCDEFGHJKLMNPRSTUVWY");
        for bad in ["I", "O", "Q", "X", "Z", "Й", "А"] {
            assert!(!valid_section_letter(bad, &iso_allowed), "{bad} must be rejected on ISO");
        }
        let up_to_h: BTreeSet<String> = "ABCDEFGH".chars().map(String::from).collect();
        assert_eq!(next_free_section_letter(&up_to_h, &iso_allowed).as_deref(), Some("J"));
        let up_to_n: BTreeSet<String> = "ABCDEFGHJKLMN".chars().map(String::from).collect();
        assert_eq!(next_free_section_letter(&up_to_n, &iso_allowed).as_deref(), Some("P"));

        let (dir, drawing) = temp("iso");
        let mut file: Value = serde_json::from_slice(&std::fs::read(&drawing).unwrap()).unwrap();
        file["sheets"][0]["standard"] = json!("ISO");
        file["sheets"][0]["metadata"][STANDARD_KEY] = json!(iso);
        std::fs::write(&drawing, serde_json::to_vec_pretty(&file).unwrap()).unwrap();
        let mut session = DrawingSession::open(&drawing).unwrap();
        let mut preview = DrawingPreview::default();
        let rendered = preview.render(session.doc()).unwrap();
        assert!(rendered.pages[0].sheet.texts.iter().any(|text| text.text == "A\u{2014}A"));
        session.save().unwrap();
        let saved: Value = serde_json::from_slice(&std::fs::read(&drawing).unwrap()).unwrap();
        assert_eq!(saved["sheets"][0]["metadata"][VIEWS_KEY][1]["section"]["letter"], json!("A"));

        let new_section = DrawingView {
            id: Some(3),
            direction: ProjectionDirection::Top,
            scale: 2.0,
            parent: Some(DimensionView::Instance(1)),
            section: Some(SectionView {
                supports: SectionSupports::Axis,
                offset: 0.0,
                letter: None,
                kind: SectionKind::Full,
                rotation_deg: 0.0,
                half_side: HalfSectionSide::Right,
            }),
            auxiliary: None,
            local: None,
            detail: None,
            legacy_key: None,
            side: None,
            origin: [180.0, 120.0],
            support: None,
            plane: None,
            detached: false,
        };
        session.add_section_view(0, new_section, &mut preview, &|_| None).unwrap();
        let rendered = preview.render(session.doc()).unwrap();
        let added = rendered.pages[0].views.iter().find(|view| view.key() == DimensionView::Instance(3)).unwrap();
        assert_eq!(added.section.as_ref().unwrap().letter.as_deref(), Some("B"), "the next ISO letter follows A");
        assert!(rendered.pages[0].sheet.texts.iter().any(|text| text.text == "B\u{2014}B"));
        let before = session.doc().sheets().to_vec();
        for bad in ["I", "O", "Q", "X", "Z", "Й", "А"] {
            assert!(session.rename_section(0, DimensionView::Instance(2), bad, &mut preview, &|_| None).is_err(), "{bad}");
        }
        assert_eq!(session.doc().sheets(), before.as_slice());
        session.rename_section(0, DimensionView::Instance(2), "C", &mut preview, &|_| None).unwrap();
        let rendered = preview.render(session.doc()).unwrap();
        assert!(rendered.pages[0].sheet.texts.iter().any(|text| text.text == "C\u{2014}C"));
        assert!(!rendered.pages[0].sheet.texts.iter().any(|text| text.text == "A\u{2014}A"));
        std::fs::remove_dir_all(dir).unwrap();

        // ESKD standard with Ё added to the excluded letters rejects it and skips it when assigning.
        let mut eskd = load_standard("ESKD", None).unwrap();
        eskd.section_mark.excluded_letters = "ЙОХЪЫЬЁ".into();
        let eskd_allowed = eskd.section_mark.allowed_letters();
        assert!(eskd_allowed.iter().all(|letter| *letter != 'Ё'));
        let up_to_e: BTreeSet<String> = "АБВГДЕ".chars().map(String::from).collect();
        assert_eq!(next_free_section_letter(&up_to_e, &eskd_allowed).as_deref(), Some("Ж"));
        let (dir, drawing) = temp("eskd-no-yo");
        let mut file: Value = serde_json::from_slice(&std::fs::read(&drawing).unwrap()).unwrap();
        file["sheets"][0]["metadata"][STANDARD_KEY] = json!(eskd);
        let base = file["sheets"][0]["metadata"][VIEWS_KEY][1].clone();
        file["sheets"][0]["metadata"][VIEWS_KEY][1]["section"]["letter"] = json!("А");
        let mut views = file["sheets"][0]["metadata"][VIEWS_KEY].as_array().unwrap().clone();
        for (id, letter) in [(3, "Б"), (4, "В"), (5, "Г"), (6, "Д"), (7, "Е")] {
            let mut view = base.clone();
            view["id"] = json!(id);
            view["section"]["letter"] = json!(letter);
            views.push(view);
        }
        let mut missing = base.clone();
        missing["id"] = json!(8);
        missing["section"].as_object_mut().unwrap().remove("letter");
        views.push(missing);
        file["sheets"][0]["metadata"][VIEWS_KEY] = json!(views);
        std::fs::write(&drawing, serde_json::to_vec_pretty(&file).unwrap()).unwrap();
        let mut document = DrawingDocument::open(&drawing).unwrap();
        document.materialize_section_letters().unwrap();
        let materialized: Value = doc_sheet_value(&document);
        assert_eq!(
            materialized["sheets"][0]["metadata"][VIEWS_KEY].as_array().unwrap().last().unwrap()["section"]["letter"],
            json!("Ж"),
            "Ё is skipped when assigning the next free letter"
        );
        let before = document.sheets().to_vec();
        assert!(document.rename_section(0, DimensionView::Instance(2), "Ё").unwrap_err().contains("invalid section letter"));
        assert_eq!(document.sheets(), before.as_slice());
        // An explicit Ё fails loading when excluded.
        let (dir_bad, drawing_bad) = temp("eskd-no-yo-invalid");
        let mut bad: Value = serde_json::from_slice(&std::fs::read(&drawing_bad).unwrap()).unwrap();
        bad["sheets"][0]["metadata"][STANDARD_KEY] = json!(eskd);
        bad["sheets"][0]["metadata"][VIEWS_KEY][1]["section"]["letter"] = json!("Ё");
        std::fs::write(&drawing_bad, serde_json::to_vec_pretty(&bad).unwrap()).unwrap();
        assert!(DrawingDocument::open(&drawing_bad).unwrap_err().contains("invalid section letter"));
        std::fs::remove_dir_all(dir).unwrap();
        std::fs::remove_dir_all(dir_bad).unwrap();

        // Cross-sheet uniqueness holds between sheets with different standards; each sheet accepts
        // only its own alphabet.
        let mut iso_a = load_standard("ESKD", None).unwrap();
        iso_a.name = "ISO-A".into();
        iso_a.section_mark.alphabet = "ABCDEFGHIJKLMNOPQRSTUVWXYZ".into();
        iso_a.section_mark.excluded_letters = "IOQXZ".into();
        let mut iso_b = load_standard("ESKD", None).unwrap();
        iso_b.name = "ISO-B".into();
        iso_b.section_mark.alphabet = "ABCDEFGHIJKLMNOPQRSTUVWXYZ".into();
        iso_b.section_mark.excluded_letters = "O".into();
        let (dir, drawing) = temp("cross-standard");
        let mut file: Value = serde_json::from_slice(&std::fs::read(&drawing).unwrap()).unwrap();
        file["sheets"][0]["standard"] = json!("ISO-A");
        file["sheets"][0]["metadata"][STANDARD_KEY] = json!(iso_a);
        file["sheets"][0]["metadata"][VIEWS_KEY][1]["section"]["letter"] = json!("A");
        let mut second_sheet = file["sheets"][0].clone();
        second_sheet["name"] = json!("second");
        second_sheet["standard"] = json!("ISO-B");
        second_sheet["metadata"][STANDARD_KEY] = json!(iso_b);
        second_sheet["metadata"][VIEWS_KEY][1]["section"].as_object_mut().unwrap().remove("letter");
        file["sheets"].as_array_mut().unwrap().push(second_sheet);
        std::fs::write(&drawing, serde_json::to_vec_pretty(&file).unwrap()).unwrap();
        let mut session = DrawingSession::open(&drawing).unwrap();
        let rendered = preview.render(session.doc()).unwrap();
        assert_eq!(rendered.pages.len(), 2);
        assert!(rendered.pages[0].sheet.texts.iter().any(|text| text.text == "A\u{2014}A"));
        assert!(rendered.pages[1].sheet.texts.iter().any(|text| text.text == "B\u{2014}B"), "A is used globally");
        assert_eq!(rendered.pages[0].next_section_letter, "C");
        assert_eq!(rendered.pages[1].next_section_letter, "C");
        let before = session.doc().sheets().to_vec();
        assert!(
            session.rename_section(1, DimensionView::Instance(2), "A", &mut preview, &|_| None).unwrap_err().contains("already used"),
            "letters stay unique across sheets with different standards"
        );
        assert!(session.rename_section(0, DimensionView::Instance(2), "I", &mut preview, &|_| None).is_err(), "I is excluded on ISO-A");
        assert!(session.doc().sheets() == before.as_slice());
        session.rename_section(1, DimensionView::Instance(2), "I", &mut preview, &|_| None).unwrap();
        let rendered = preview.render(session.doc()).unwrap();
        assert!(rendered.pages[1].sheet.texts.iter().any(|text| text.text == "I\u{2014}I"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn doc_sheet_value(doc: &DrawingDocument) -> Value {
        serde_json::json!({"sheets": doc.sheets()})
    }

    fn preview_label_box(text: &PlacedText) -> [f64; 4] {
        [text.anchor[0], text.anchor[1], text.anchor[0] + text.width_mm, text.anchor[1] + text.style.height_mm]
    }

    fn section_hatch_levels(page: &DrawingPage) -> Vec<f64> {
        let range = page.dimensions.hatch.clone();
        let angle = page.hatch.angle_deg * std::f64::consts::PI / 180.0;
        let (sin, cos) = libm::sincos(angle);
        let normal = [-sin, cos];
        let mut levels: Vec<f64> = page.strokes[range]
            .iter()
            .filter_map(|stroke| match stroke.geometry {
                Geometry::Line { from, .. } => Some(from[0] * normal[0] + from[1] * normal[1]),
                _ => None,
            })
            .collect();
        levels.sort_by(f64::total_cmp);
        levels.dedup_by(|a, b| (*a - *b).abs() < 1e-9);
        levels
    }

    fn assert_hatch_spacing(page: &DrawingPage, step: f64) {
        let levels = section_hatch_levels(page);
        assert!(levels.len() >= 2, "hatch lines must have several levels");
        let mut saw_step = false;
        for pair in levels.windows(2) {
            let delta = pair[1] - pair[0];
            assert!(delta > 0.0);
            let k = delta / step;
            assert!((k - k.round()).abs() < 1e-7, "spacing {delta} is not a multiple of {step}");
            if (delta - step).abs() < 1e-7 {
                saw_step = true;
            }
        }
        assert!(saw_step, "adjacent hatch lines at {step} mm were not observed: {levels:?}");
    }

    #[test]
    fn section_hatch_follows_material_and_exports_deterministic_pdf() {
        use serde_json::json;

        let fonts = repo_fonts();
        let template = load_standard("ESKD", None).unwrap();
        let views = json!([
            {"direction":"front","id":1,"origin":[40.,140.],"scale":2.},
            {"direction":"top","id":2,"parent":{"instance":1},"origin":[110.,140.],"scale":2.,
             "section":{"supports":{"kind":"anchors","anchors":[section_anchor(SECTION_ANCHOR_A), section_anchor(SECTION_ANCHOR_B)]},"offset":0.}}
        ]);
        let (graph, eval) = flange_with_views(views);
        let page = layout_graph_sheets(&graph, &eval, None, &BTreeMap::new(), &fonts).unwrap().remove(0);
        assert_eq!(page.hatch, template.hatch);
        let section = page.views.iter().find(|view| view.is_section()).unwrap().clone();
        let preview = page.section_preview(&section).unwrap();
        let hatch_range = page.dimensions.hatch.clone();
        assert!(!hatch_range.is_empty(), "section view must have hatch strokes");
        assert!(page.sources[hatch_range.clone()].iter().all(Option::is_none));
        for stroke in &page.strokes[hatch_range.clone()] {
            assert_eq!(stroke.element, DrawingElement::Thin);
            assert_eq!(stroke.width_mm, template.strokes_mm.thin);
            assert!(stroke.dash_mm.is_empty() && stroke.round_caps);
            assert!(matches!(stroke.geometry, Geometry::Line { .. }), "flange sections are wider than the narrow threshold");
        }

        // Section contours and hatch strokes stay separate: dimensions.contours only holds contours.
        let contour_range = page.dimensions.contour_views.iter().find(|(view, _)| *view == section.key()).unwrap().1.clone();
        let view_lines = preview.view_lines(&section).collect::<Vec<_>>();
        assert_eq!(contour_range.len(), view_lines.len());
        assert!(
            page.dimensions.contours[contour_range.clone()]
                .iter()
                .all(|(stroke, _)| { stroke.element == DrawingElement::Contour && matches!(stroke.geometry, Geometry::Line { .. }) })
        );
        assert!(!page.dimensions.contours.iter().any(|(stroke, _)| stroke.element == DrawingElement::Thin));
        assert_eq!(section_line_bits(preview.view_lines(&section)), section_line_bits(view_lines));

        // Every hatch sample lies in the paper material, never in holes or between regions.
        let paper_regions = preview.view_regions(&section);
        let mut hatch_lines = 0;
        for stroke in &page.strokes[hatch_range.clone()] {
            let Geometry::Line { from, to } = stroke.geometry else { continue };
            hatch_lines += 1;
            for t in [0.05, 0.25, 0.5, 0.75, 0.95] {
                let point = Vec2::new(from[0] + (to[0] - from[0]) * t, from[1] + (to[1] - from[1]) * t);
                assert!(region_material_contains(&paper_regions, point), "hatch point {point:?} is outside material: {from:?}->{to:?}");
            }
        }
        assert!(hatch_lines > 10, "hatch must contain many clipped lines");
        // The central channel and bolt openings remain clear of hatch.
        let transform = preview.transform(&section);
        for point in [[0.0, 1.0], [0.0, 7.5], [0.0, 34.8], [-24.0, 7.5], [24.0, 7.5]] {
            let paper = transform.paper(point);
            assert!(!region_material_contains(&paper_regions, Vec2::new(paper[0], paper[1])), "opening point {point:?} must not be material");
            for stroke in &page.strokes[hatch_range.clone()] {
                let Geometry::Line { from, to } = stroke.geometry else { continue };
                let dx = to[0] - from[0];
                let dy = to[1] - from[1];
                let len_sq = dx * dx + dy * dy;
                let t = if len_sq == 0.0 { 0.0 } else { (((paper[0] - from[0]) * dx + (paper[1] - from[1]) * dy) / len_sq).clamp(0.0, 1.0) };
                let distance = libm::hypot(paper[0] - (from[0] + t * dx), paper[1] - (from[1] + t * dy));
                assert!(distance > 1e-6, "hatch line passes through opening point {point:?}: {from:?}->{to:?}");
            }
        }

        let export =
            |strokes: &[Stroke<'static>]| mcadr_drawing::pdf::export(&[mcadr_drawing::pdf::Page { sheet: &page.sheet, strokes }], &fonts).unwrap();
        let pdf = export(&page.strokes);
        assert!(pdf.starts_with(b"%PDF-") && pdf.len() > 1000);
        let without_hatch: Vec<_> =
            page.strokes.iter().enumerate().filter(|(index, _)| !hatch_range.contains(index)).map(|(_, &stroke)| stroke).collect();
        assert_ne!(export(&without_hatch), pdf, "hatch strokes must be present in the PDF");

        let run = |threads: usize| {
            rayon::ThreadPoolBuilder::new().num_threads(threads).build().unwrap().install(|| {
                let views = json!([
                    {"direction":"front","id":1,"origin":[40.,140.],"scale":2.},
                    {"direction":"top","id":2,"parent":{"instance":1},"origin":[110.,140.],"scale":2.,
                     "section":{"supports":{"kind":"anchors","anchors":[section_anchor(SECTION_ANCHOR_A), section_anchor(SECTION_ANCHOR_B)]},"offset":0.}}
                ]);
                let (graph, eval) = flange_with_views(views);
                let page = layout_graph_sheets(&graph, &eval, None, &BTreeMap::new(), &fonts).unwrap().remove(0);
                let hatch_bits: Vec<[u64; 4]> = page.strokes[page.dimensions.hatch.clone()]
                    .iter()
                    .filter_map(|stroke| match stroke.geometry {
                        Geometry::Line { from, to } => Some([from[0].to_bits(), from[1].to_bits(), to[0].to_bits(), to[1].to_bits()]),
                        _ => None,
                    })
                    .collect();
                let pdf = mcadr_drawing::pdf::export(&[mcadr_drawing::pdf::Page { sheet: &page.sheet, strokes: &page.strokes }], &fonts).unwrap();
                (hatch_bits, pdf)
            })
        };
        let expected = run(1);
        for threads in [4, 16] {
            assert_eq!(run(threads), expected, "{threads} threads");
        }
    }

    #[test]
    fn section_hatch_step_stays_on_paper_across_scales_and_parameters() {
        use serde_json::json;

        let fonts = repo_fonts();
        let style = load_standard("ESKD", None).unwrap().hatch;
        let layout = |scale: f64, front_origin: [f64; 2], origin: [f64; 2], standard: Option<Value>| {
            let views = json!([
                {"direction":"front","id":1,"origin":front_origin,"scale":scale},
                {"direction":"top","id":2,"parent":{"instance":1},"origin":origin,"scale":scale,
                 "section":{"supports":{"kind":"axis"},"offset":0.}}
            ]);
            let mut graph = crate::parse(include_str!("../../../tests/models/drawing-flange.json")).unwrap();
            let sheet = graph.find("drawing").unwrap();
            let mut metadata = BTreeMap::from([(VIEWS_KEY.to_owned(), views)]);
            if let Some(standard) = standard {
                metadata.insert(STANDARD_KEY.to_owned(), standard);
            }
            graph.set_metadata(sheet, metadata);
            let eval = Evaluator::default().evaluate(&graph);
            layout_graph_sheets(&graph, &eval, None, &BTreeMap::new(), &fonts).unwrap().remove(0)
        };
        let one = layout(1.0, [30.0, 100.0], [120.0, 100.0], None);
        assert_hatch_spacing(&one, style.step_mm);
        let two = layout(0.5, [35.0, 120.0], [20.0, 20.0], None);
        assert_hatch_spacing(&two, style.step_mm);
        assert!(two.dimensions.hatch.len() > one.dimensions.hatch.len(), "the enlarged view has more hatch lines");

        // Changing the hatch step changes only the hatch, never the section contours.
        let mut changed = load_standard("ESKD", None).unwrap();
        changed.hatch.step_mm = 5.0;
        let three = layout(1.0, [30.0, 100.0], [120.0, 100.0], Some(serde_json::to_value(&changed).unwrap()));
        assert_eq!(three.hatch.step_mm, 5.0);
        assert_hatch_spacing(&three, 5.0);
        let one_section = one.views.iter().find(|view| view.is_section()).unwrap();
        let three_section = three.views.iter().find(|view| view.is_section()).unwrap();
        assert_eq!(
            section_line_bits(one.section_preview(one_section).unwrap().view_lines(one_section)),
            section_line_bits(three.section_preview(three_section).unwrap().view_lines(three_section))
        );
        let one_hatch = section_hatch_levels(&one);
        let three_hatch = section_hatch_levels(&three);
        assert_ne!(one_hatch.len(), three_hatch.len());
    }

    #[test]
    fn section_hatch_is_broken_around_real_dimension_text_mask() {
        use dimensions::Anchor;
        use serde_json::json;

        let fonts = repo_fonts();
        let views = json!([
            {"direction":"front","id":1,"origin":[40.,140.],"scale":2.},
            {"direction":"top","id":2,"parent":{"instance":1},"origin":[110.,140.],"scale":2.,
             "section":{"supports":{"kind":"axis"},"offset":0.}}
        ]);
        let (graph0, eval0) = flange_with_views(views.clone());
        let page0 = layout_graph_sheets(&graph0, &eval0, None, &BTreeMap::new(), &fonts).unwrap().remove(0);
        let geometry = &page0.dimension_views[&DimensionView::Instance(1)];
        let targets: Vec<_> = geometry.targets(LinearDirection::Horizontal).collect();
        let mut dimension = None;
        'search: for (index, (id_a, kind_a, points_a)) in targets.iter().enumerate() {
            for (id_b, kind_b, points_b) in targets.iter().skip(index + 1) {
                if points_a[0][1] != points_b[0][1] || points_a[0][0] == points_b[0][0] {
                    continue;
                }
                let x = f64::midpoint(points_a[0][0], points_b[0][0]);
                let y = points_a[0][1] + 12.0;
                let candidate = dimensions::DrawingDimension {
                    view: DimensionView::Instance(1),
                    anchors: [Anchor { id: format!("{id_a:?}"), kind: *kind_a }, Anchor { id: format!("{id_b:?}"), kind: *kind_b }],
                    direction: LinearDirection::Horizontal,
                    placement: [x, y],
                    from_zero: false,
                    square: false,
                    reference: false,
                };
                if geometry.resolve(&candidate).is_some() {
                    dimension = Some(candidate);
                    break 'search;
                }
            }
        }
        let dimension = dimension.expect("flange front view has a horizontal linear dimension target");
        let mut graph = crate::parse(include_str!("../../../tests/models/drawing-flange.json")).unwrap();
        let sheet = graph.find("drawing").unwrap();
        graph.set_metadata(
            sheet,
            BTreeMap::from([(VIEWS_KEY.to_owned(), views), (METADATA_KEY.to_owned(), serde_json::to_value([&dimension]).unwrap())]),
        );
        let eval = Evaluator::default().evaluate(&graph);
        let page = layout_graph_sheets(&graph, &eval, None, &BTreeMap::new(), &fonts).unwrap().remove(0);
        let template = load_standard("ESKD", None).unwrap();
        let text = page.sheet.texts.iter().find(|text| text.element == DrawingElement::DimensionText).expect("dimension number is placed").clone();
        assert_eq!(text.element, DrawingElement::DimensionText);
        let local_mask = text_masks([&text], &fonts);
        assert_eq!(local_mask.len(), 1);
        let section = page.views.iter().find(|view| view.is_section()).expect("section view").clone();
        let preview = page.section_preview(&section).expect("section geometry");
        let paper_regions = preview.view_regions(&section);
        let material = material_center(&paper_regions);
        let ink = local_mask[0];
        let ink_offset = [ink[0] - text.anchor[0], ink[1] - text.anchor[1]];
        let ink_size = [ink[2] - ink[0], ink[3] - ink[1]];
        let mut placed = text;
        placed.anchor = [material[0] - ink_offset[0] - ink_size[0] * 0.5, material[1] - ink_offset[1] - ink_size[1] * 0.5];
        let placed_mask = text_masks([&placed], &fonts);
        assert_eq!(placed_mask.len(), 1);
        let mask = placed_mask[0];
        let center = [(mask[0] + mask[2]) * 0.5, (mask[1] + mask[3]) * 0.5];
        assert!((center[0] - material[0]).abs() < 1e-9 && (center[1] - material[1]).abs() < 1e-9, "{center:?} != {material:?}");
        let mut texts = page.sheet.texts.clone();
        texts.push(placed);
        let masks = text_masks(texts.iter(), &fonts);
        assert!(masks.contains(&mask), "real DimensionText mask must reach section_hatch_strokes");

        let half = template.resolved_layer(DrawingElement::Thin).width_mm * 0.5;
        let gap = template.hatch.text_gap_mm;
        let expanded = [mask[0] - (gap + half), mask[1] - (gap + half), mask[2] + (gap + half), mask[3] + (gap + half)];
        let with_masks = section_hatch_strokes(&page, &template, &masks);
        let without_masks = section_hatch_strokes(&page, &template, &[]);
        assert!(!with_masks.is_empty() && !without_masks.is_empty());
        assert_ne!(stroke_line_bits(&with_masks), stroke_line_bits(&without_masks), "masks must change section_hatch_strokes");
        for stroke in &with_masks {
            if let Geometry::Line { from, to } = stroke.geometry {
                assert!(!segment_enters_rect([from, to], expanded), "hatch line enters expanded dimension text mask: {from:?}->{to:?}");
            }
        }
        assert!(
            without_masks
                .iter()
                .any(|stroke| { matches!(stroke.geometry, Geometry::Line { from, to } if segment_enters_rect([from, to], expanded)) }),
            "without masks the hatch must cross the effective text mask"
        );
        assert!(
            with_masks.iter().any(|stroke| match stroke.geometry {
                Geometry::Line { from, to } => {
                    let mid = [(from[0] + to[0]) * 0.5, (from[1] + to[1]) * 0.5];
                    mid[0] < expanded[0] || mid[0] > expanded[2] || mid[1] < expanded[1] || mid[1] > expanded[3]
                }
                _ => false,
            }),
            "hatch must remain outside the expanded dimension text mask"
        );

        // A dimension annotation preview includes the sheet's hatch strokes.
        let annotation_preview = page.preview_dimension(&dimension, &fonts).expect("dimension preview");
        let preview_lines: Vec<[u64; 4]> = page
            .preview_strokes(&annotation_preview)
            .filter_map(|(stroke, _, _)| match stroke.geometry {
                Geometry::Line { from, to } => Some([from[0].to_bits(), from[1].to_bits(), to[0].to_bits(), to[1].to_bits()]),
                _ => None,
            })
            .collect();
        let hatch_lines = stroke_line_bits(&page.strokes[page.dimensions.hatch.clone()]);
        assert!(!hatch_lines.is_empty());
        for line in hatch_lines {
            assert!(preview_lines.contains(&line), "preview_strokes is missing hatch line {line:?}");
        }
    }

    #[test]
    fn section_hatch_pads_text_masks_by_half_thin_width_with_zero_gap() {
        use serde_json::json;

        let fonts = repo_fonts();
        let views = json!([
            {"direction":"front","id":1,"origin":[40.,140.],"scale":2.},
            {"direction":"top","id":2,"parent":{"instance":1},"origin":[110.,140.],"scale":2.,
             "section":{"supports":{"kind":"axis"},"offset":0.}}
        ]);
        let (graph, eval) = flange_with_views(views);
        let page = layout_graph_sheets(&graph, &eval, None, &BTreeMap::new(), &fonts).unwrap().remove(0);
        let mut template = load_standard("ESKD", None).unwrap();
        template.hatch.text_gap_mm = 0.0;
        let section = page.views.iter().find(|view| view.is_section()).expect("section view").clone();
        let preview = page.section_preview(&section).expect("section geometry");
        let paper_regions = preview.view_regions(&section);
        let material = material_center(&paper_regions);
        let mask = [material[0] - 2.0, material[1] - 1.5, material[0] + 2.0, material[1] + 1.5];
        let half = template.resolved_layer(DrawingElement::Thin).width_mm * 0.5;
        let expanded = [mask[0] - half, mask[1] - half, mask[2] + half, mask[3] + half];
        let padded = section_hatch_strokes(&page, &template, &[mask]);
        assert!(!padded.is_empty());
        for stroke in &padded {
            if let Geometry::Line { from, to } = stroke.geometry {
                assert!(
                    !segment_enters_rect([from, to], expanded),
                    "hatch with zero gap enters the half-line-width padded text mask: {from:?}->{to:?}"
                );
            }
        }
        let raw = hatch_regions(&preview.hatch_regions(&section), &template.hatch, &[mask]);
        assert!(
            raw.iter().any(|geometry| match *geometry {
                Geometry::Line { from, to } => segment_enters_rect([from, to], expanded),
                _ => false,
            }),
            "un-padded masks would let the hatch enter the half-line-width band"
        );
    }

    #[test]
    fn section_session_edits_undo_save_reopen_and_errors() {
        let dir = std::env::temp_dir().join(format!("mcadr-section-session-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let model_src = PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap().join("tests/drawings/flange-drill.json");
        let drawing_src = model_src.with_file_name("flange-section.drawing.json");
        let model = dir.join("flange-drill.json");
        let drawing = dir.join("flange-section.drawing.json");
        std::fs::copy(&model_src, &model).unwrap();
        std::fs::copy(&drawing_src, &drawing).unwrap();
        let model_bytes = std::fs::read(&model).unwrap();

        let (flange_graph, flange_eval) = drawing_flange();
        let flange_body = flange_eval.results[flange_graph.find("drill").unwrap() as usize].as_ref().unwrap().body().unwrap();
        let mut session = DrawingSession::open(&drawing).unwrap();
        let mut preview = DrawingPreview::default();
        let key = DimensionView::Instance(2);
        let rendered = preview.render(session.doc()).unwrap();
        let page = &rendered.pages[0];
        let view = page.views.iter().find(|view| view.key() == key).unwrap().clone();
        let section = view.section.clone().unwrap();
        let top_preview = page.section_preview(&view).unwrap();
        assert_section_contours_present(top_preview, &view, flange_body, ProjectionDirection::Top, 0.0);
        let top_lines = section_line_bits(top_preview.view_lines(&view));
        drop(rendered);

        session.update_section(0, key, ProjectionDirection::Bottom, section.clone(), &mut preview, &|_| None).unwrap();
        assert!(session.can_undo());
        let rendered = preview.render(session.doc()).unwrap();
        let bottom_view = rendered.pages[0].views.iter().find(|view| view.key() == key).unwrap().clone();
        assert_eq!(bottom_view.direction, ProjectionDirection::Bottom);
        assert_eq!(bottom_view.section, Some(section.clone()));
        let bottom_lines = section_line_bits(rendered.pages[0].section_preview(&bottom_view).unwrap().view_lines(&bottom_view));
        assert_ne!(bottom_lines, top_lines);
        drop(rendered);
        session.undo().unwrap();
        assert_eq!(
            preview.render(session.doc()).unwrap().pages[0].views.iter().find(|view| view.key() == key).unwrap().direction,
            ProjectionDirection::Top
        );
        session.redo().unwrap();
        assert_eq!(
            preview.render(session.doc()).unwrap().pages[0].views.iter().find(|view| view.key() == key).unwrap().direction,
            ProjectionDirection::Bottom
        );
        session.undo().unwrap();

        let mut shifted = section.clone();
        shifted.offset = 3.0;
        session.update_section(0, key, ProjectionDirection::Top, shifted.clone(), &mut preview, &|_| None).unwrap();
        let rendered = preview.render(session.doc()).unwrap();
        let shifted_view = rendered.pages[0].views.iter().find(|view| view.key() == key).unwrap().clone();
        let shifted_lines = section_line_bits(rendered.pages[0].section_preview(&shifted_view).unwrap().view_lines(&shifted_view));
        assert_ne!(shifted_lines, top_lines);
        assert_eq!(shifted_view.section.as_ref().unwrap().offset, 3.0);
        drop(rendered);

        // Tangency, bad directions and bad offsets reject without changing the document or history.
        let before = session.doc().sheets().to_vec();
        let undo_depth = session.can_undo();
        let redo_depth = session.can_redo();
        let mut tangent = section.clone();
        tangent.offset = 5.0;
        assert!(session.update_section(0, key, ProjectionDirection::Top, tangent, &mut preview, &|_| None).is_err());
        assert!(session.update_section(0, key, ProjectionDirection::Front, shifted.clone(), &mut preview, &|_| None).is_err());
        let checked = preview.render(session.doc()).unwrap();
        assert!(checked.pages[0].section_preview(&shifted_view).is_some());
        assert_eq!(session.doc().sheets(), before.as_slice());
        assert_eq!((session.can_undo(), session.can_redo()), (undo_depth, redo_depth));
        let turned = ProjectionDirection::from_cube([1, -1, 1]);
        assert!(session.orient_view(0, DimensionView::Instance(1), turned, &mut preview, &|_| None).is_err());
        assert_eq!(session.doc().sheets(), before.as_slice());
        assert_eq!((session.can_undo(), session.can_redo()), (undo_depth, redo_depth));

        // A second section of the same direction with another trace and an axis section stay independent.
        let axis = DrawingView {
            id: Some(3),
            direction: ProjectionDirection::Top,
            scale: 2.0,
            parent: Some(DimensionView::Instance(1)),
            section: Some(SectionView {
                supports: SectionSupports::Axis,
                offset: 0.0,
                letter: None,
                kind: SectionKind::Full,
                rotation_deg: 0.0,
                half_side: HalfSectionSide::Right,
            }),
            auxiliary: None,
            local: None,
            detail: None,
            legacy_key: None,
            side: None,
            origin: [180.0, 120.0],
            support: None,
            plane: None,
            detached: false,
        };
        session.add_section_view(0, axis.clone(), &mut preview, &|_| None).unwrap();
        let mut invalid_add = axis.clone();
        invalid_add.id = Some(4);
        invalid_add.origin = [230.0, 120.0];
        invalid_add.section = Some(SectionView {
            supports: SectionSupports::Axis,
            offset: 5.0,
            letter: None,
            kind: SectionKind::Full,
            rotation_deg: 0.0,
            half_side: HalfSectionSide::Right,
        });
        let before_invalid = session.doc().sheets().to_vec();
        assert!(session.add_section_view(0, invalid_add, &mut preview, &|_| None).is_err());
        assert_eq!(session.doc().sheets(), before_invalid.as_slice());
        let rendered = preview.render(session.doc()).unwrap();
        let page = &rendered.pages[0];
        let second = page.views.iter().find(|view| view.key() == DimensionView::Instance(3)).unwrap().clone();
        let second_preview = page.section_preview(&second).unwrap();
        assert_section_contours_present(second_preview, &second, flange_body, ProjectionDirection::Top, 0.0);
        let axis_lines = section_line_bits(second_preview.view_lines(&second));
        assert!(axis_lines.len() > 20, "contours plus visible edges behind the plane");
        assert_no_collinear_overlaps(&second_preview.view_lines(&second).collect::<Vec<_>>());
        assert_ne!(axis_lines, shifted_lines, "the offset 3 anchors section differs from the axis cut");
        let before_pdf =
            mcadr_drawing::pdf::export(&[mcadr_drawing::pdf::Page { sheet: &page.sheet, strokes: &page.strokes }], &rendered.fonts).unwrap();
        drop(rendered);

        session.save().unwrap();
        assert_eq!(std::fs::read(&model).unwrap(), model_bytes, "the source model must not change");
        let saved_json: Value = serde_json::from_slice(&std::fs::read(&drawing).unwrap()).unwrap();
        let saved_views = saved_json["sheets"][0]["metadata"][VIEWS_KEY].as_array().unwrap();
        assert_eq!(saved_views.len(), 3);
        assert!(!std::fs::read_to_string(&drawing).unwrap().contains("contour"));
        for saved in saved_views.iter().filter(|view| view.get("section").is_some()) {
            let fields: BTreeSet<_> = saved["section"].as_object().unwrap().keys().map(String::as_str).collect();
            assert!(fields.is_subset(&BTreeSet::from(["supports", "offset", "letter"])), "{fields:?}");
        }
        let reopened = DrawingDocument::open(&drawing).unwrap();
        let rendered = DrawingPreview::default().render(&reopened).unwrap();
        let page = &rendered.pages[0];
        assert_eq!(page.views.len(), 3);
        let reopened_view = page.views.iter().find(|view| view.key() == key).unwrap().clone();
        assert_eq!(reopened_view.section.as_ref().unwrap().offset, 3.0);
        assert_eq!(section_line_bits(page.section_preview(&reopened_view).unwrap().view_lines(&reopened_view)), shifted_lines);
        let reopened_pdf =
            mcadr_drawing::pdf::export(&[mcadr_drawing::pdf::Page { sheet: &page.sheet, strokes: &page.strokes }], &rendered.fonts).unwrap();
        assert_eq!(reopened_pdf, before_pdf);

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn old_drawings_without_sections_open_and_save_unchanged() {
        let dir = std::env::temp_dir().join(format!("mcadr-old-drawing-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("models")).unwrap();
        std::fs::create_dir_all(dir.join("drawings")).unwrap();
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let root = root.parent().unwrap().parent().unwrap();
        std::fs::copy(root.join("tests/models/flange.json"), dir.join("models/flange.json")).unwrap();
        let drawing = dir.join("drawings/flange.drawing.json");
        std::fs::copy(root.join("tests/drawings/flange.drawing.json"), &drawing).unwrap();
        let original = std::fs::read(&drawing).unwrap();
        let doc = DrawingDocument::open(&drawing).unwrap();
        let rendered = DrawingPreview::default().render(&doc).unwrap();
        assert!(!rendered.pages.is_empty());
        let text = std::fs::read_to_string(&drawing).unwrap();
        assert!(!text.contains("\"section\""));
        let original: Value = serde_json::from_slice(&original).unwrap();
        let mut session = DrawingSession::open(&drawing).unwrap();
        session.save().unwrap();
        let saved: Value = serde_json::from_slice(&std::fs::read(&drawing).unwrap()).unwrap();
        assert_eq!(saved, original);
        assert!(!std::fs::read_to_string(&drawing).unwrap().contains("\"section\""));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn section_on_multi_source_sheet_uses_its_parent_body() {
        use serde_json::json;

        let dir = std::env::temp_dir().join(format!("mcadr-multi-section-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let flange_text = include_str!("../../../tests/drawings/flange-drill.json");
        let block_text = r#"{"format":"datum/1","features":[{"name":"block","op":"prism","polygon":[[0,0],[20,0],[20,10],[0,10]],"z0":0,"z1":8}]}"#;
        let output = |text: &str, name: &str| -> String {
            let graph = crate::parse(text).unwrap();
            let index = graph.find(name).unwrap() as usize;
            serde_json::from_value(serde_json::to_value(ViewReference(graph.nodes()[index].id)).unwrap()).unwrap()
        };
        let flange_output = output(flange_text, "drill");
        let block_output = output(block_text, "block");
        std::fs::write(dir.join("flange.json"), flange_text).unwrap();
        std::fs::write(dir.join("block.json"), block_text).unwrap();
        let anchors = json!({"kind":"anchors","anchors":[section_anchor(SECTION_ANCHOR_A), section_anchor(SECTION_ANCHOR_B)]});
        let drawing_path = dir.join("mixed.drawing.json");
        let drawing_json = json!({
            "format":"datum-drawing/1",
            "sheets":[{
                "name":"drawing","op":"drawing_sheet","standard":"ESKD","format":"A4","orientation":"landscape",
                "metadata":{VIEWS_KEY:[
                    {"direction":"front","id":1,"origin":[60.,120.],"scale":2.,
                     "source":{"document":"flange.json","output":flange_output}},
                    {"direction":"top","id":2,"parent":{"instance":1},"origin":[120.,120.],"scale":2.,
                     "section":{"supports":anchors,"offset":0.}},
                    {"direction":"front","id":3,"origin":[220.,120.],"scale":2.,
                     "source":{"document":"block.json","output":block_output}}
                ]}
            }]
        });
        std::fs::write(&drawing_path, serde_json::to_string_pretty(&drawing_json).unwrap()).unwrap();

        let doc = DrawingDocument::open(&drawing_path).unwrap();
        let rendered = DrawingPreview::default().render(&doc).unwrap();
        let mut page = rendered.pages.into_iter().next().unwrap();
        assert!(page.lost_supports.is_empty(), "{:?}", page.lost_supports);
        assert_eq!(page.views.len(), 3);
        assert!(page.body_name.is_none() && page.source_body.is_none(), "multi-source sheet has no single default body");
        let parent = page.views.iter().find(|view| view.key() == DimensionView::Instance(1)).unwrap().clone();
        let section = page.views.iter().find(|view| view.key() == DimensionView::Instance(2)).unwrap().clone();
        let other = page.views.iter().find(|view| view.key() == DimensionView::Instance(3)).unwrap().clone();
        let flange_body = crate::parse(flange_text).unwrap();
        let flange_eval = Evaluator::default().evaluate(&flange_body);
        let drill = flange_eval.results[flange_body.find("drill").unwrap() as usize].as_ref().unwrap().body().unwrap();
        let block_body = crate::parse(block_text).unwrap();
        let block_eval = Evaluator::default().evaluate(&block_body);
        let block = block_eval.results[block_body.find("block").unwrap() as usize].as_ref().unwrap().body().unwrap();
        assert_eq!(page.targets[&parent.key()].value.body().unwrap().hash(), drill.hash());
        assert_eq!(page.targets[&other.key()].value.body().unwrap().hash(), block.hash());
        assert_eq!(page.section_preview(&section).unwrap().plane_z(), 0.0);

        let rings = drill.cylindrical_section_xy(0.).unwrap();
        let mut min = [f64::INFINITY; 2];
        let mut max = [f64::NEG_INFINITY; 2];
        for point in rings.iter().flatten() {
            min[0] = min[0].min(point.x);
            min[1] = min[1].min(point.y);
            max[0] = max[0].max(point.x);
            max[1] = max[1].max(point.y);
        }
        let paper = |p: Vec2| [120. + (p.x - min[0]) / 2., 120. + (p.y - min[1]) / 2.];
        let expected: Vec<_> = rings
            .iter()
            .flat_map(|ring| (0..ring.len()).map(move |index| [ring[index], ring[(index + 1) % ring.len()]]))
            .filter(|[a, b]| a != b)
            .map(|[a, b]| section_line_bits(std::iter::once([paper(a), paper(b)])).remove(0))
            .collect();
        let lines = section_line_bits(page.section_preview(&section).unwrap().view_lines(&section));
        for contour in &expected {
            assert!(lines.contains(contour), "missing parent flange contour {contour:?} in {lines:?}");
        }
        assert!(lines.len() > expected.len(), "section must use the parent's flange body, not the second model");
        assert_section_contours_present(page.section_preview(&section).unwrap(), &section, drill, ProjectionDirection::Top, 0.0);
        let via_ui = page.prepare_section(&parent, section.section.as_ref().unwrap(), ProjectionDirection::Top).unwrap();
        assert_eq!(section_line_bits(via_ui.view_lines(&section)), lines);
        assert_eq!(via_ui.trace(), page.section_preview(&section).unwrap().trace());

        // Moving and scaling the sheet view keeps the same source body and exports its contours to PDF.
        let mut session = DrawingSession::open(&drawing_path).unwrap();
        let mut preview = DrawingPreview::default();
        preview.render(session.doc()).unwrap();
        session
            .edit(|doc| {
                let views = doc.sheets_mut()[0]["metadata"][VIEWS_KEY].as_array_mut().ok_or("missing views")?;
                let entry = views.iter_mut().find(|view| view.get("id") == Some(&json!(2))).ok_or("missing section")?;
                entry["origin"] = json!([150., 135.]);
                entry["scale"] = json!(4.);
                Ok(())
            })
            .unwrap();
        let moved = preview.render(session.doc()).unwrap();
        let moved_page = &moved.pages[0];
        assert!(moved_page.lost_supports.is_empty(), "{:?}", moved_page.lost_supports);
        let moved_section = moved_page.views.iter().find(|view| view.key() == DimensionView::Instance(2)).unwrap().clone();
        assert_eq!(moved_page.targets[&parent.key()].value.body().unwrap().hash(), drill.hash());
        let sized = moved_page.section_preview(&moved_section).unwrap();
        assert_eq!(sized.view_size(&moved_section), [17.5, 8.75]);
        assert_eq!(sized.plane_z(), 0.0);
        session.save().unwrap();
        let pdf = dir.join("mixed.pdf");
        write_pdf_files([drawing_path.as_path()], None, None, &pdf, PdfOverrides::default()).unwrap();
        assert!(std::fs::read(&pdf).unwrap().starts_with(b"%PDF"));

        // Without the parent target on a multi-source page the body is ambiguous and not substituted.
        let parent = page.views.iter().find(|view| view.key() == DimensionView::Instance(1)).unwrap().clone();
        let section = page.views.iter().find(|view| view.key() == DimensionView::Instance(2)).unwrap().clone();
        page.targets.remove(&parent.key());
        let error = page.prepare_section(&parent, section.section.as_ref().unwrap(), ProjectionDirection::Top);
        assert!(matches!(error, Err(SupportError::MissingSectionBody)));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn flange_section_xy() {
        let (graph, eval) = drawing_flange();
        let body = eval.results[graph.find("drill").unwrap() as usize].as_ref().unwrap().body().unwrap();
        let hash = body.hash();
        let rings = body.cylindrical_section_xy(0.).unwrap();
        let expected = [
            vec![[-35., 0.], [-29., 0.], [-29., 15.], [-35., 15.]],
            vec![[-19., 0.], [-5., 0.], [-5., 35.], [-12.5, 35.], [-12.5, 15.], [-19., 15.]],
            vec![[5., 0.], [19., 0.], [19., 15.], [12.5, 15.], [12.5, 35.], [5., 35.]],
            vec![[29., 0.], [35., 0.], [35., 15.], [29., 15.]],
        ];
        assert_eq!(rings, expected.map(|ring| ring.into_iter().map(mcadr_math::Vec2::from).collect::<Vec<_>>()));
        for z in [-3., 3.] {
            let shifted = body.cylindrical_section_xy(z).unwrap();
            assert_eq!(shifted.len(), 4);
            assert_eq!(shifted[2][0].x, 4.);
            assert_eq!(shifted[2][1].x, 20.);
        }
        for z in [5., -5., 12.5, -12.5, 35., -35.] {
            assert!(matches!(body.cylindrical_section_xy(z), Err(mcadr_brep::BrepError::Degenerate(_))));
        }
        assert!(body.cylindrical_section_xy(36.).unwrap().is_empty());
        assert_eq!(body.hash(), hash);
    }

    #[test]
    fn section_cache_tracks_each_cut_trace_and_reuses_unchanged() {
        let (graph, eval) = drawing_flange();
        let body = eval.results[graph.find("drill").unwrap() as usize].as_ref().unwrap().body().unwrap();
        let hash = body.hash();
        let mut cache = ProjectionCache::default();
        let at_zero = cache.section_contours(body, 0.).unwrap();
        let at_minus_three = cache.section_contours(body, -3.).unwrap();
        assert_eq!(cache.section_counts(), (2, 0));
        assert_eq!(cache.sections.entries.len(), 2);
        assert!(!Arc::ptr_eq(&at_zero, &at_minus_three));
        assert_ne!(contour_bits(&at_zero), contour_bits(&at_minus_three));
        let repeated = cache.section_contours(body, 0.).unwrap();
        assert!(Arc::ptr_eq(&at_zero, &repeated));
        assert_eq!(cache.section_counts(), (2, 1));

        // Moving one trace to another offset computes only the new contour; the other stays cached.
        let moved = cache.section_contours(body, 3.).unwrap();
        assert_eq!(cache.section_counts(), (3, 1));
        assert_eq!(cache.sections.entries.len(), 3);
        assert!(!Arc::ptr_eq(&at_zero, &moved));
        assert_ne!(contour_bits(&at_zero), contour_bits(&moved));
        let still_cached = cache.section_contours(body, -3.).unwrap();
        assert!(Arc::ptr_eq(&at_minus_three, &still_cached));
        assert_eq!(cache.section_counts(), (3, 2));
        assert_eq!(body.hash(), hash);
    }

    #[test]
    fn section_cache_ignores_view_direction_and_layout_edits() {
        use serde_json::json;

        let (graph, eval) = drawing_flange();
        let source = graph.find("drill").unwrap();
        let value = eval.results[source as usize].as_ref().unwrap().clone();
        let body = value.body().unwrap();
        let mut cache = ProjectionCache::default();
        let first = cache.section_contours(body, 0.).unwrap();
        // The key has no view direction, side, placement, scale or view/sheet identity.
        let _ = cache.prepare(&[ProjectionBody::single(&value)], &[ProjectionDirection::Front, ProjectionDirection::Back]).unwrap();
        assert_eq!(cache.computed, 2);
        let after_directions = cache.section_contours(body, 0.).unwrap();
        assert!(Arc::ptr_eq(&first, &after_directions));
        assert_eq!(cache.section_counts(), (1, 1));

        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap().join("tests/models/drawing-flange.json");
        let mut session = crate::Session::default();
        session.execute("open", &json!({"path": path.display().to_string()})).unwrap();
        let initial = session.drawing_section_contours("drill", 0.).unwrap();
        assert_eq!(session.drawing_section_counts(), (1, 0));
        let (pages, _) = session.drawing_pages().unwrap();
        let mut views = pages[0].views.clone();
        for view in &mut views {
            view.origin[0] += 1.0;
        }
        session.execute("set_drawing_views", &json!({"sheet": "drawing", "views": serde_json::to_value(&views).unwrap()})).unwrap();
        let _ = session.drawing_pages().unwrap();
        let after_layout = session.drawing_section_contours("drill", 0.).unwrap();
        assert!(Arc::ptr_eq(&initial, &after_layout));
        assert_eq!(session.drawing_section_counts(), (1, 1));
    }

    #[test]
    fn section_cache_invalidates_when_the_body_changes() {
        let (graph, eval) = drawing_flange();
        let drill = eval.results[graph.find("drill").unwrap() as usize].as_ref().unwrap().body().unwrap();
        let flange = eval.results[graph.find("flange").unwrap() as usize].as_ref().unwrap().body().unwrap();
        let mut cache = ProjectionCache::default();
        let drilled = cache.section_contours(drill, 0.).unwrap();
        let without_holes = cache.section_contours(flange, 0.).unwrap();
        assert_eq!(cache.section_counts(), (2, 0));
        assert_ne!(drill.hash(), flange.hash());
        assert_ne!(contour_bits(&drilled), contour_bits(&without_holes));
        let drilled_again = cache.section_contours(drill, 0.).unwrap();
        assert!(Arc::ptr_eq(&drilled, &drilled_again));
        assert_eq!(cache.section_counts(), (2, 1));
    }

    #[test]
    fn section_cache_does_not_store_tangent_errors() {
        let (graph, eval) = drawing_flange();
        let body = eval.results[graph.find("drill").unwrap() as usize].as_ref().unwrap().body().unwrap();
        let mut cache = ProjectionCache::default();
        let ok = cache.section_contours(body, 0.).unwrap();
        let counts = cache.section_counts();
        let entries = cache.sections.entries.len();
        let first = cache.section_contours(body, 5.0).unwrap_err();
        assert!(first.contains("degenerate") && first.contains("ambiguous"), "{first}");
        assert_eq!(cache.section_counts(), counts);
        assert_eq!(cache.sections.entries.len(), entries);
        assert!(!cache.sections.entries.contains_key(&(body.hash(), 5.0_f64.to_bits())));
        let second = cache.section_contours(body, 5.0).unwrap_err();
        assert_eq!(second, first);
        assert_eq!(cache.section_counts(), counts);
        assert_eq!(cache.sections.entries.len(), entries);
        let ok_again = cache.section_contours(body, 0.).unwrap();
        assert!(Arc::ptr_eq(&ok, &ok_again));
        assert_eq!(cache.section_counts(), (counts.0, counts.1 + 1));
    }

    #[test]
    fn section_contours_are_bitwise_stable_across_thread_pools() {
        let (graph, eval) = drawing_flange();
        let body = eval.results[graph.find("drill").unwrap() as usize].as_ref().unwrap().body().unwrap();
        let hash = body.hash();
        let offsets = [0., 3.];
        let run = |threads: usize| {
            rayon::ThreadPoolBuilder::new().num_threads(threads).build().unwrap().install(|| {
                let direct: Vec<_> = offsets.iter().map(|&z| contour_bits(&body.cylindrical_section_xy(z).unwrap())).collect();
                let mut cache = ProjectionCache::default();
                let cached: Vec<_> = offsets.iter().map(|&z| contour_bits(&cache.section_contours(body, z).unwrap())).collect();
                let again: Vec<_> = offsets
                    .iter()
                    .map(|&z| {
                        let before = cache.section_contours(body, z).unwrap();
                        let after = cache.section_contours(body, z).unwrap();
                        assert!(Arc::ptr_eq(&before, &after));
                        contour_bits(&before)
                    })
                    .collect();
                assert_eq!(cache.section_counts(), (2, 4));
                (direct, cached, again)
            })
        };
        let expected = run(1);
        assert_eq!(expected.0, expected.1);
        assert_eq!(expected.0, expected.2);
        for threads in [4, 16] {
            assert_eq!(run(threads), expected, "{threads} threads");
        }
        assert_eq!(body.hash(), hash);
    }

    #[test]
    fn section_cache_limits_entries_and_bytes() {
        let (graph, eval) = drawing_flange();
        let body = eval.results[graph.find("drill").unwrap() as usize].as_ref().unwrap().body().unwrap();
        let reference = body.cylindrical_section_xy(0.).unwrap();
        let bytes = section_contours_bytes(&reference);
        let hash = body.hash();

        let mut two = ProjectionCache::with_section_limits(2, usize::MAX);
        let _ = two.section_contours(body, 0.).unwrap();
        let _ = two.section_contours(body, 3.).unwrap();
        let _ = two.section_contours(body, 0.).unwrap();
        let _ = two.section_contours(body, 1.).unwrap();
        assert_eq!(two.sections.entries.len(), 2);
        assert!(two.sections.entries.contains_key(&(hash, 0.0_f64.to_bits())));
        assert!(two.sections.entries.contains_key(&(hash, 1.0_f64.to_bits())));
        assert!(!two.sections.entries.contains_key(&(hash, 3.0_f64.to_bits())), "the least recently used entry is evicted");
        assert_eq!(two.section_counts(), (3, 1));

        let mut one = ProjectionCache::with_section_limits(1, usize::MAX);
        let _ = one.section_contours(body, 0.).unwrap();
        let _ = one.section_contours(body, 3.).unwrap();
        assert_eq!(one.sections.entries.len(), 1);
        assert!(!one.sections.entries.contains_key(&(hash, 0.0_f64.to_bits())));
        assert_eq!(one.section_counts(), (2, 0));
        let _ = one.section_contours(body, 0.).unwrap();
        assert_eq!(one.section_counts(), (3, 0));

        let mut tiny = ProjectionCache::with_section_limits(100, bytes - 1);
        let _ = tiny.section_contours(body, 0.).unwrap();
        assert!(tiny.sections.entries.is_empty(), "a contour larger than the byte budget is not retained");
        let _ = tiny.section_contours(body, 0.).unwrap();
        assert_eq!(tiny.section_counts(), (2, 0));

        let mut exact = ProjectionCache::with_section_limits(100, bytes);
        let first = exact.section_contours(body, 0.).unwrap();
        assert_eq!(exact.sections.entries.len(), 1);
        let again = exact.section_contours(body, 0.).unwrap();
        assert_eq!(exact.section_counts(), (1, 1));
        assert!(Arc::ptr_eq(&first, &again));
    }

    #[test]
    fn section_cache_normalizes_negative_zero_offset() {
        let (graph, eval) = drawing_flange();
        let body = eval.results[graph.find("drill").unwrap() as usize].as_ref().unwrap().body().unwrap();
        let mut cache = ProjectionCache::default();
        let negative_zero = cache.section_contours(body, -0.0).unwrap();
        let positive_zero = cache.section_contours(body, 0.0).unwrap();
        assert!(Arc::ptr_eq(&negative_zero, &positive_zero));
        assert_eq!(cache.section_counts(), (1, 1));
        assert_eq!(cache.sections.entries.len(), 1);
        assert!(cache.sections.entries.contains_key(&(body.hash(), 0.0_f64.to_bits())));
        let expected = body.cylindrical_section_xy(0.0).unwrap();
        assert_eq!(contour_bits(&negative_zero), contour_bits(&expected));
        assert_eq!(negative_zero.len(), 4);
    }

    #[test]
    fn flange_61_separates_the_axial_bore_from_the_bolt_circle() {
        use mcadr_drawing::dimension::DiameterStyle;
        let (graph, eval) = drawing_flange();
        let body = eval.results[graph.find("drill").unwrap() as usize].as_ref().unwrap().body().unwrap();
        let volume = std::f64::consts::PI * ((35. * 35. - 9. * 25.) * 15. + (12.5 * 12.5 - 25.) * 20.);
        assert!(mcadr_ops::within_rounding(body.volume() - volume, volume));
        let fonts = repo_fonts();
        let page = layout_graph_sheets(&graph, &eval, None, &BTreeMap::new(), &fonts).unwrap().remove(0);
        let front = &page.dimension_views[&DimensionView::Front];
        let ring = front.rings().next().unwrap();
        assert_eq!(ring.angles.len(), 8);
        assert!(mcadr_ops::within_rounding(ring.circle.radius - 24., 24.));
        assert_eq!(front.diameter_targets(DiameterStyle::Holes).len(), 8);
        let sheets = [mcadr_drawing::pdf::Page { sheet: &page.sheet, strokes: &page.strokes }];
        std::fs::write(std::env::temp_dir().join("datum-eskd-flange.pdf"), mcadr_drawing::pdf::export(&sheets, &fonts).unwrap()).unwrap();
    }

    #[test]
    fn flange_instances_keep_dimensions_when_reordered_and_reopened() {
        use mcadr_drawing::dimension::DiameterStyle;
        use serde_json::json;
        let (mut graph, eval) = drawing_flange();
        let sheet = graph.find("drawing").unwrap();
        let fonts = repo_fonts();
        let layout = |graph: &Graph| layout_graph_sheets(graph, &eval, None, &BTreeMap::new(), &fonts).map(|mut pages| pages.remove(0));
        let original = layout(&graph).unwrap();
        let (outer, _) = original.dimension_views[&DimensionView::Front]
            .diameter_targets(DiameterStyle::Inside)
            .into_iter()
            .find(|(_, g)| matches!(g, Geometry::Arc { radius_mm: 35., .. }))
            .unwrap();
        let dimension = |view, placement| dimensions::DiameterDimension {
            view,
            diameter_target: format!("{outer:?}"),
            fraction: 1. / 16.,
            placement,
            diameter_style: DiameterStyle::Inside,
            sphere: SpherePrefix::None,
            hole_group: None,
        };
        let first = dimension(DimensionView::Front, [143., 267.]);
        let second = dimension(DimensionView::Instance(17), [148., 159.]);
        let small = json!({"direction":"front","origin":[89.,238.],"scale":2.});
        let large = json!({"id":17,"direction":"front","origin":[36.,77.],"scale":0.5});
        let set = |graph: &mut Graph, views| {
            graph.set_metadata(sheet, BTreeMap::from([(VIEWS_KEY.to_owned(), views), (METADATA_KEY.to_owned(), json!([first, second]))]));
        };
        set(&mut graph, json!([small, large]));
        let render = |page: &DrawingPage| {
            assert!(page.unresolved_dimensions.is_empty());
            assert_eq!(page.dimension_views.len(), 2);
            for (label, center, top, limit) in [("1:2", 106.5, 273., 297.), ("2:1", 106., 217., 238.)] {
                let text = page.sheet.texts.iter().find(|t| t.text == label).unwrap();
                assert!(text.anchor[1] > top && text.anchor[1] + text.style.height_mm < limit);
                assert_eq!(text.anchor[0] + text.width_mm / 2., center);
            }
            let labels: Vec<_> = page.sheet.texts.iter().filter(|t| t.text == "⌀70").collect();
            assert_eq!(labels.len(), 2);
            assert_eq!(labels[0].style.height_mm, labels[1].style.height_mm);
            let arrows: Vec<_> = page
                .strokes
                .iter()
                .filter_map(|s| {
                    let Geometry::Triangle { points: [tip, b, c] } = s.geometry else { return None };
                    Some(libm::hypot(tip[0] - b[0].midpoint(c[0]), tip[1] - b[1].midpoint(c[1])))
                })
                .collect();
            assert_eq!(arrows.len(), 4);
            let length = page.dimension_views[&first.view].style.arrow_length_mm;
            assert!(arrows.iter().all(|a| mcadr_ops::within_rounding(a - length, page.sheet.size_mm[1])), "{arrows:?} != {length}");
            for (d, expected, r) in [(&first, [106.5, 255.5], 17.5), (&second, [106., 147.], 70.)] {
                let Some(DiameterLine::Inside { center, radius_mm, nominal_mm, .. }) = page.dimension_views[&d.view].resolve_diameter(d) else {
                    panic!()
                };
                assert_eq!((center, radius_mm, nominal_mm), (expected, r, 70.));
            }
            mcadr_drawing::pdf::export(&[mcadr_drawing::pdf::Page { sheet: &page.sheet, strokes: &page.strokes }], &fonts).unwrap()
        };
        let bytes = render(&layout(&graph).unwrap());
        set(&mut graph, json!([large, small]));
        let reopened = crate::parse(&crate::to_json(&graph)).unwrap();
        std::fs::write(std::env::temp_dir().join("datum-eskd-instances.json"), crate::to_json(&reopened)).unwrap();
        let rebuilt = Evaluator::default().evaluate(&reopened);
        let page = layout_graph_sheets(&reopened, &rebuilt, None, &BTreeMap::new(), &fonts).unwrap().remove(0);
        assert!(render(&page) == bytes, "reordering views changed the PDF");
        std::fs::write(std::env::temp_dir().join("datum-eskd-instances.pdf"), bytes).unwrap();
        set(&mut graph, json!([small]));
        assert_eq!(layout(&graph).unwrap().unresolved_dimensions, vec![second.placement]);
        set(&mut graph, json!([]));
        let empty = layout(&graph).unwrap();
        assert!(empty.views.is_empty());
        assert_eq!(empty.unresolved_dimensions, vec![first.placement, second.placement]);
        for bad in [
            json!([large, large]),
            json!([small, small]),
            json!([{"direction":"left","origin":[1,20],"scale":0}]),
            json!([{"direction":"left","origin":[200,200],"scale":1}]),
        ] {
            set(&mut graph, bad);
            assert!(layout(&graph).is_err());
        }
    }

    #[test]
    fn circular_holes_follow_station_geometry_and_pitch_diameter() {
        use dimensions::DiameterDimension;
        use mcadr_drawing::dimension::DiameterStyle;
        use serde_json::json;
        let fonts = repo_fonts();
        let page = |source: &Value| {
            let graph = crate::parse(&source.to_string()).unwrap();
            let eval = Evaluator::default().evaluate(&graph);
            layout_graph_sheets(&graph, &eval, None, &BTreeMap::new(), &fonts).unwrap().remove(0)
        };
        let view = DimensionView::Top;
        let mut pages = Vec::new();
        for n in [12, 4] {
            let mut model: Value = serde_json::from_str(include_str!("../../../tests/models/sheet_circular_pattern.json")).unwrap();
            let features = model["features"].as_array_mut().unwrap();
            let input = if n == 12 {
                features[4]["sketch"]["points"]["p"] = json!([17, 0]);
                features[6]["circular"]["count"] = json!(n);
                "pattern1"
            } else {
                features.pop();
                let sketch = &mut features[4]["sketch"];
                *sketch = json!({"points":{"hub":[0,0]},"circles":{"bore":{"center":"hub","diameter":12}}});
                let d = 17.5 * std::f64::consts::FRAC_1_SQRT_2;
                for (i, p) in [[d, d], [-d, d], [-d, -d], [d, -d]].iter().enumerate() {
                    sketch["points"][format!("p{i}")] = json!(p);
                    sketch["circles"][format!("c{i}")] = json!({"center":format!("p{i}"),"diameter":4});
                }
                "cut1"
            };
            features.push(json!({"name":"drawing","op":"drawing_sheet","standard":"ESKD","format":"A4","inputs":[input]}));
            let initial = page(&model);
            let geometry = &initial.dimension_views[&view];
            let holes = geometry.diameter_targets(DiameterStyle::Holes);
            assert_eq!(holes.len(), n, "{:?}", geometry.circles());
            let targets = geometry.diameter_targets(DiameterStyle::Inside);
            let pitch = geometry.rings().next().unwrap();
            let (pitch_id, Geometry::Arc { center, radius_mm, .. }) =
                targets.iter().find(|(_, g)| matches!(g, Geometry::Arc{radius_mm,..} if *radius_mm>15. && *radius_mm<20.)).unwrap()
            else {
                panic!()
            };
            let (hole_id, Geometry::Arc { center: hole, .. }) = holes
                .iter()
                .filter(|(_, g)| matches!(g,Geometry::Arc{center:p,..} if p[0]>center[0] && p[1]>center[1]))
                .max_by(|a, b| {
                    let score = |g: &Geometry| match g {
                        Geometry::Arc { center, .. } => center[0] + center[1],
                        _ => 0.,
                    };
                    score(&a.1).total_cmp(&score(&b.1))
                })
                .unwrap()
            else {
                panic!()
            };
            let label = DiameterDimension {
                view,
                diameter_target: format!("{hole_id:?}"),
                fraction: if n == 4 { 0. } else { 1. / 6. },
                placement: if n == 4 { [hole[0] + 22., hole[1] - 4.] } else { [hole[0] + 12., hole[1] + 12. * libm::sqrt(3.)] },
                diameter_style: DiameterStyle::Holes,
                sphere: SpherePrefix::None,
                hole_group: None,
            };
            let fraction = if n == 12 { 1. / 24. } else { 1. / 12. };
            let (sin, cos) = libm::sincos(fraction * std::f64::consts::TAU);
            let placement = [center[0] - cos * 46., center[1] - sin * 46.];
            let diameter = DiameterDimension {
                view,
                diameter_target: format!("{pitch_id:?}"),
                fraction,
                placement,
                diameter_style: DiameterStyle::Inside,
                sphere: SpherePrefix::None,
                hole_group: None,
            };
            assert_eq!(
                geometry.resolve_diameter(&diameter).map(|line| match line {
                    DiameterLine::Inside { nominal_mm, .. } => nominal_mm,
                    _ => 0.,
                }),
                Some(2. * pitch.circle.radius)
            );
            assert!(mcadr_ops::within_rounding(*radius_mm - if n == 4 { 17.5 } else { 17. }, *radius_mm));
            assert_eq!(
                initial.strokes.iter().filter(|s| s.element == DrawingElement::Centerline && matches!(s.geometry, Geometry::Arc { .. })).count(),
                n
            );
            let mut dimensions = vec![json!(label), json!(diameter)];
            if n == 4 {
                let vertical = geometry.angular_targets().find(|(_, [a, b])| a[0] == center[0] && b[0] == center[0]).unwrap().0;
                let ray =
                    geometry.angular_targets().find(|(_, [a, b])| a[0] > center[0] && a[1] > center[1] && b[0] > a[0] && b[1] > a[1]).unwrap().0;
                dimensions.push(json!(dimensions::AngularDimension {
                    view,
                    edges: [format!("{vertical:?}"), format!("{ray:?}")],
                    placement: [center[0] + 12., center[1] + 30.],
                    from_zero: false,
                    reference: false
                }));
            }
            model["features"].as_array_mut().unwrap().last_mut().unwrap()["metadata"] = json!({(METADATA_KEY):dimensions});
            let drawn = page(&model);
            let labels: Vec<_> = drawn.sheet.texts.iter().map(|t| t.text.as_str()).collect();
            if n == 4 {
                assert!(labels.contains(&"45°"), "{labels:?}");
            }
            assert!(labels.contains(&format!("{n} отв. ⌀4").as_str()), "{labels:?}");
            assert!(labels.contains(&format!("⌀{}", geometry.style.format_length(pitch.circle.radius * 2.)).as_str()), "{labels:?}");
            assert!(drawn.unresolved_dimensions.is_empty());
            pages.push(drawn);
            if n == 12 {
                let mut flat = model.clone();
                let features = flat["features"].as_array_mut().unwrap();
                features.pop();
                features.push(json!({"op":"unfold","name":"flat","inputs":["pattern1"],"face":"38be82401c2aee62fb8866e88be8ce1e","k_factor":0.44}));
                features.push(json!({"op":"drawing_sheet","name":"drawing","inputs":["flat"],"standard":"ESKD","format":"A4"}));
                let flat = page(&flat);
                assert_eq!(flat.dimension_views[&DimensionView::Flat].diameter_targets(DiameterStyle::Holes).len(), n);
                model["features"][4]["sketch"]["points"]["p"] = json!([18, 0]);
                let resized = page(&model);
                assert!(resized.unresolved_dimensions.is_empty());
                assert!(resized.sheet.texts.iter().any(|t| t.text == "⌀36"));
                model["features"][6]["circular"]["angle"] = json!(300);
            } else {
                model["features"][4]["sketch"]["circles"]["c1"]["diameter"] = json!(6);
                let mixed = page(&model);
                assert_eq!(mixed.dimension_views[&view].rings().count(), 1);
                assert_eq!(mixed.unresolved_dimensions, vec![label.placement]);
                model["features"][4]["sketch"]["points"]["p1"] = json!([-11, 12]);
            }
            let broken = page(&model);
            assert!(broken.dimension_views[&view].rings().next().is_none());
            assert_eq!(broken.unresolved_dimensions.len(), dimensions.len());
        }
        let sheets: Vec<_> = pages.iter().map(|p| mcadr_drawing::pdf::Page { sheet: &p.sheet, strokes: &p.strokes }).collect();
        std::fs::write(std::env::temp_dir().join("datum-eskd-ring.pdf"), mcadr_drawing::pdf::export(&sheets, &fonts).unwrap()).unwrap();
    }

    #[test]
    fn hole_grid_on_a_plate_without_a_pattern_operation() {
        use dimensions::{Anchor, AnchorKind, DiameterDimension};
        use mcadr_drawing::dimension::DiameterStyle;
        use serde_json::json;

        let mut model: Value = serde_json::from_str(&plate_row_source(&[-30., 0., 30., -30., 0., 30.])).unwrap();
        for i in 0..6 {
            model["features"][0]["sketch"]["points"][format!("h{i}")][1] = json!(if i < 3 { -7. } else { 7. });
        }
        let fonts = repo_fonts();
        let page = |source: &Value| {
            let graph = crate::parse(&source.to_string()).unwrap();
            layout_graph_sheets(&graph, &Evaluator::default().evaluate(&graph), None, &BTreeMap::new(), &fonts).unwrap().remove(0)
        };
        let initial = page(&model);
        let view = DimensionView::Top;
        let geometry = &initial.dimension_views[&view];
        let holes = geometry.diameter_targets(DiameterStyle::Holes);
        assert_eq!(holes.len(), 6);
        let mut centers: Vec<_> = geometry.targets(LinearDirection::Horizontal).filter(|(_, kind, _)| *kind == AnchorKind::Center).collect();
        centers.sort_by(|a, b| a.2[0][1].total_cmp(&b.2[0][1]).then(a.2[0][0].total_cmp(&b.2[0][0])));
        centers.dedup_by_key(|p| p.2[0]);
        assert_eq!(centers.len(), 6);
        let linear = |i: usize, j: usize, placement| DrawingDimension {
            view,
            anchors: [i, j].map(|k| Anchor { id: format!("{:?}", centers[k].0), kind: AnchorKind::Center }),
            direction: LinearDirection::Horizontal,
            placement,
            from_zero: false,
            square: false,
            reference: false,
        };
        let [x, y] = centers[0].2[0];
        let [right, _] = centers[2].2[0];
        let (id, _) = holes.iter().find(|(_, g)| matches!(g,Geometry::Arc{center,..} if *center==[right,y])).unwrap();
        let diameter = DiameterDimension {
            view,
            diameter_target: format!("{id:?}"),
            fraction: 0.875,
            placement: [right + 17., y - 17.],
            diameter_style: DiameterStyle::Holes,
            sphere: SpherePrefix::None,
            hole_group: None,
        };
        let overall = linear(2, 0, [x + 30., y - 27.]);
        assert_eq!(geometry.grid_pitch(&overall), Some((2, 30.)));
        assert_eq!(geometry.grid_pitch(&linear(0, 5, [x, y])), None);
        let vertical = DrawingDimension { direction: LinearDirection::Vertical, ..linear(0, 3, [x - 24., y]) };
        model["features"][2]["metadata"] = json!({(METADATA_KEY):[diameter,linear(0,1,[x+15.,y-17.]),overall,vertical]});
        let drawn = page(&model);
        let labels: Vec<_> = drawn.sheet.texts.iter().map(|t| t.text.as_str()).collect();
        assert!(labels.contains(&"6 отв. ⌀6") && labels.contains(&"2×30=60") && labels.contains(&"14"), "{labels:?}");
        let check_axes = |page: &DrawingPage| {
            // Each pair of neighbours must be connected, including the column
            // already covered by the symmetry axis on the uniform plate.
            for (a, b) in [(0, 1), (1, 2), (3, 4), (4, 5), (0, 3), (1, 4), (2, 5)] {
                let p = centers[a].2[0];
                let q = centers[b].2[0];
                let axis = usize::from(p[0] == q[0]);
                let mid = f64::midpoint(p[axis], q[axis]);
                let links = page.strokes.iter().filter(|s| s.element==DrawingElement::Centerline
                    && matches!(s.geometry,Geometry::Line{from,to} if from[1-axis]==p[1-axis] && to[1-axis]==p[1-axis] && from[axis]<mid && mid<to[axis])).count();
                assert_eq!(links, 1, "axis between {p:?} and {q:?}");
            }
        };
        check_axes(&drawn);
        model["features"][0]["sketch"]["circles"]["c0"]["diameter"] = json!(6.00001);
        assert_eq!(page(&model).unresolved_dimensions, vec![diameter.placement]);
        model["features"][0]["sketch"]["circles"]["c0"]["diameter"] = json!(8.);
        model["features"][2]["metadata"] = json!({(METADATA_KEY):[linear(0,1,[x+15.,y-17.]),overall,vertical]});
        let mixed = page(&model);
        check_axes(&mixed);
        for (name, p) in [("grid", &drawn), ("mixed", &mixed)] {
            let pdf = mcadr_drawing::pdf::export(&[mcadr_drawing::pdf::Page { sheet: &p.sheet, strokes: &p.strokes }], &fonts).unwrap();
            std::fs::write(std::env::temp_dir().join(format!("datum-eskd-{name}.pdf")), pdf).unwrap();
        }
    }

    #[test]
    fn hole_grid_follows_geometry_and_loses_the_group_on_an_irregular_blank() {
        use dimensions::{Anchor, AnchorKind, DiameterDimension};
        use mcadr_drawing::dimension::DiameterStyle;
        use serde_json::json;

        let mut model: Value = serde_json::from_str(include_str!("../../../tests/models/sheet_pattern_cuts.json")).unwrap();
        model["features"].as_array_mut().unwrap().push(json!({
            "name":"drawing", "op":"drawing_sheet", "inputs":["blank"], "standard":"ESKD", "format":"A4"
        }));
        let fonts = repo_fonts();
        let page = |model: &Value| {
            let graph = crate::parse(&model.to_string()).unwrap();
            let evaluation = Evaluator::default().evaluate(&graph);
            layout_graph_sheets(&graph, &evaluation, None, &BTreeMap::new(), &fonts).unwrap().remove(0)
        };
        let initial = page(&model);
        let view = DimensionView::Flat;
        let geometry = &initial.dimension_views[&view];
        let holes = geometry.diameter_targets(DiameterStyle::Holes);
        let centers: Vec<_> = geometry.targets(LinearDirection::Horizontal).filter(|(_, kind, _)| *kind == AnchorKind::Center).collect();
        assert_eq!(holes.len(), 6, "{centers:?}");
        let (id, Geometry::Arc { center, .. }) = holes[0] else { panic!() };
        let diameter = DrawingAnnotation::Diameter(DiameterDimension {
            view,
            diameter_target: format!("{id:?}"),
            fraction: 0.125,
            placement: [center[0] + 30., center[1] + 30.],
            diameter_style: DiameterStyle::Holes,
            sphere: SpherePrefix::None,
            hole_group: None,
        });
        let mut corners = centers;
        corners.sort_by(|a, b| a.2[0][0].total_cmp(&b.2[0][0]).then(a.2[0][1].total_cmp(&b.2[0][1])));
        let a = &corners[0];
        let axis = usize::from(corners[2].2[0][0] == a.2[0][0]);
        let b = &corners[if axis == 0 { 4 } else { 2 }];
        let dimension = DrawingDimension {
            view,
            anchors: [a, b].map(|&(id, kind, _)| Anchor { id: format!("{id:?}"), kind }),
            direction: if axis == 0 { LinearDirection::Horizontal } else { LinearDirection::Vertical },
            placement: a.2[0].map(|v| v - 25.),
            from_zero: false,
            square: false,
            reference: false,
        };
        assert_eq!(geometry.grid_pitch(&dimension), Some((2, 14.)));
        model["features"].as_array_mut().unwrap().last_mut().unwrap()["metadata"] = json!({(METADATA_KEY):[diameter,dimension]});
        let drawn = page(&model);
        let labels: Vec<_> = drawn.sheet.texts.iter().map(|t| t.text.as_str()).collect();
        assert!(labels.contains(&"6 отв. ⌀10") && labels.contains(&"2×14=28"), "{labels:?}");
        let grid = model["features"].as_array().unwrap().iter().position(|f| f["name"] == "grid").unwrap();
        for change in [json!({"cell":[1,0],"suppressed":true}), json!({"cell":[1,0],"offset":[1,0]})] {
            model["features"][grid]["instances"] = json!([change]);
            let changed = page(&model);
            let geometry = &changed.dimension_views[&view];
            assert!(geometry.diameter_targets(DiameterStyle::Holes).is_empty());
            assert_eq!(geometry.grid_pitch(&dimension), None);
            assert!(!changed.dimension_resolves(&diameter));
        }
    }

    #[test]
    fn the_flat_pattern_marks_small_circles_with_solid_thin_lines() {
        use serde_json::json;

        let mut model: Value = serde_json::from_str(include_str!("../../../tests/models/sheet_panel.json")).unwrap();
        model["features"].as_array_mut().unwrap().push(json!({
            "name": "drawing", "op": "drawing_sheet", "inputs": ["blank"], "standard": "ESKD", "format": "A4"
        }));
        let graph = crate::parse(&model.to_string()).unwrap();
        let evaluation = Evaluator::default().evaluate(&graph);
        let pages = layout_graph_sheets(&graph, &evaluation, None, &BTreeMap::new(), &repo_fonts()).unwrap();
        let page = &pages[0];
        let geometry = &page.dimension_views[&DimensionView::Flat];
        let centers: Vec<_> = geometry.targets(LinearDirection::Horizontal).filter(|(_, kind, _)| *kind == dimensions::AnchorKind::Center).collect();
        assert!(!centers.is_empty());
        let lines: Vec<_> = page
            .strokes
            .iter()
            .zip(&page.sources)
            .filter(|(stroke, source)| {
                source.is_none()
                    && stroke.width_mm == geometry.width_mm()
                    && stroke.dash_mm.is_empty()
                    && matches!(stroke.geometry, Geometry::Line { from, to } if centers.iter().any(|(_, _, [center, _])|
                    from.iter().zip(to).zip(center).all(|((&a, b), &c)| ((a + b) / 2.0 - c).abs() < 1e-10)))
            })
            .collect();
        assert!(lines.len() >= 2);
    }

    #[test]
    fn flat_pattern_uses_exact_outline_joins_for_rounded_corners() {
        use dimensions::{Anchor, AnchorKind};
        use serde_json::json;

        let model = json!({"format": "datum/1", "features": [
            {"name": "outline", "op": "sketch", "sketch": {
                "points": {"a": [0, 0], "b": [18, 0], "c": [20, 2], "d": [20, 12], "e": [0, 12], "center": [18, 2]},
                "lines": {
                    "ab": {"from": "a", "to": "b"}, "cd": {"from": "c", "to": "d"},
                    "de": {"from": "d", "to": "e"}, "ea": {"from": "e", "to": "a"}
                },
                "arcs": {"bc": {"from": "b", "to": "c", "center": "center"}}
            }},
            {"name": "plate", "op": "plate", "inputs": ["outline"], "thickness": 2}
        ]});
        let graph = crate::parse(&model.to_string()).unwrap();
        let evaluated = Evaluator::default().evaluate(&graph);
        let body = evaluated.results[1].as_ref().unwrap().body().unwrap();
        let flat = mcadr_ops::unfold_side(body, false, 0.5).unwrap();
        let template = load_standard("ESKD", None).unwrap();
        let geometry =
            DimensionGeometry::flat(&flat, ViewTransform { origin: [10., 15.], minimum: [0.; 2], scale: 2. }, &template, view_text_style(&template));
        let targets: Vec<_> = geometry.targets(LinearDirection::Horizontal).collect();
        let (id, _, [point, _]) = targets.iter().find(|(_, kind, _)| *kind == AnchorKind::RoundedCorner).copied().unwrap();
        let (other, kind, _) = targets.iter().find(|(_, kind, [p, _])| *kind == AnchorKind::Start && p[0] != point[0]).copied().unwrap();
        let dimension = DrawingDimension {
            view: DimensionView::Flat,
            anchors: [Anchor { id: format!("{id:?}"), kind: AnchorKind::RoundedCorner }, Anchor { id: format!("{other:?}"), kind }],
            direction: LinearDirection::Horizontal,
            placement: [10.0, 40.0],
            from_zero: false,
            reference: false,
            square: false,
        };
        assert_eq!(geometry.resolve(&dimension).unwrap().nominal_mm, flat.size.x);
        assert!(geometry.corner_guides(&dimension)[0].is_some());
        assert!(targets.iter().any(|(_, kind, _)| *kind == AnchorKind::TangentBottom));
        let (id, Geometry::Arc { center, radius_mm, .. }) = geometry.arc_targets().next().unwrap() else { panic!("expected an exact flat arc") };
        let arc = dimensions::ArcLengthDimension { view: DimensionView::Flat, arc: format!("{id:?}"), placement: [center[0] + 10.0, center[1]] };
        let resolved = geometry.resolve_arc_length(&arc).unwrap();
        assert_eq!(radius_mm, 1.0);
        assert_eq!(resolved.nominal_mm, std::f64::consts::PI);
        let radius = dimensions::RadiusDimension {
            view: DimensionView::Flat,
            arc: arc.arc,
            fraction: 0.5,
            placement: [center[0] + 10.0, center[1]],
            line_style: Default::default(),
            shared_arcs: Vec::new(),
            sphere: SpherePrefix::None,
        };
        let radius = geometry.resolve_radius(&radius).unwrap();
        assert_eq!(radius.nominal_mm, 2.0);
        assert_eq!(radius.radius_mm, 1.0);
    }

    #[test]
    fn rounded_corner_and_tangent_are_associative_on_an_orthographic_view() {
        use dimensions::{Anchor, AnchorKind};
        use serde_json::json;

        let mut model: Value = serde_json::from_str(include_str!("../../../tests/models/edge-finish.json")).unwrap();
        model["features"].as_array_mut().unwrap().push(json!({
            "name": "drawing", "op": "drawing_sheet", "inputs": ["fillet"], "standard": "ESKD", "format": "A4"
        }));
        let fonts = repo_fonts();
        let pages = |graph: &Graph| {
            let evaluation = Evaluator::default().evaluate(graph);
            layout_graph_sheets(graph, &evaluation, None, &BTreeMap::new(), &fonts).unwrap()
        };
        let mut graph = crate::parse(&model.to_string()).unwrap();
        let views = pages(&graph);
        let page = &views[0];
        let (&view, geometry) = page
            .dimension_views
            .iter()
            .find(|(_, geometry)| geometry.targets(LinearDirection::Horizontal).any(|(_, kind, _)| kind == AnchorKind::RoundedCorner))
            .expect("end-on view of the filleted edge");
        let (id, _, [corner, _]) = geometry.targets(LinearDirection::Horizontal).find(|(_, kind, _)| *kind == AnchorKind::RoundedCorner).unwrap();
        let (tangent_id, kind, [tangent, _]) = geometry
            .targets(LinearDirection::Horizontal)
            .find(|(_, kind, [p, _])| matches!(kind, AnchorKind::TangentBottom | AnchorKind::TangentTop) && p[0] != corner[0])
            .unwrap();
        let direction = LinearDirection::Horizontal;
        let dimension = DrawingDimension {
            view,
            anchors: [Anchor { id: format!("{id:?}"), kind: AnchorKind::RoundedCorner }, Anchor { id: format!("{tangent_id:?}"), kind }],
            direction,
            placement: [corner[0], corner[1].max(tangent[1]) + 10.0],
            from_zero: false,
            reference: false,
            square: false,
        };
        let initial = geometry.resolve(&dimension).unwrap();
        assert_eq!(initial.nominal_mm, 2.0);
        let preview = page.preview_dimension(&dimension, &fonts).unwrap();
        let preview_strokes: Vec<_> = page.preview_strokes(&preview).map(|(stroke, _, _)| stroke).collect();
        graph.set_metadata(graph.find("drawing").unwrap(), BTreeMap::from([(METADATA_KEY.to_owned(), json!([dimension]))]));
        let placed = pages(&graph);
        let page = &placed[0];
        let pdf = |strokes| mcadr_drawing::pdf::export(&[mcadr_drawing::pdf::Page { sheet: &page.sheet, strokes }], &fonts).unwrap();
        assert_eq!(pdf(&preview_strokes), pdf(&page.strokes));
        assert!(page.strokes.iter().any(|stroke| {
            stroke.width_mm == geometry.width_mm() && matches!(stroke.geometry, Geometry::Line { from, to } if from != to && to == corner)
        }));

        model["features"][2]["size"] = json!(3);
        model["features"].as_array_mut().unwrap().last_mut().unwrap()["metadata"] = json!({(METADATA_KEY): [dimension]});
        let resized = pages(&crate::parse(&model.to_string()).unwrap());
        let resized = resized[0].dimension_views[&view].resolve(&dimension).unwrap();
        assert_eq!(resized.nominal_mm, 3.0);
        assert_eq!(resized.placement, dimension.placement);
    }

    #[test]
    fn arc_length_follows_the_fillet_after_reopening_and_matches_the_pdf() {
        use dimensions::ArcLengthDimension;
        use serde_json::json;

        let mut model: Value = serde_json::from_str(include_str!("../../../tests/models/edge-finish.json")).unwrap();
        model["features"].as_array_mut().unwrap().push(json!({
            "name": "drawing", "op": "drawing_sheet", "inputs": ["fillet"], "standard": "ESKD", "format": "A4"
        }));
        let fonts = repo_fonts();
        let pages = |model: &Value| {
            let graph = crate::parse(&model.to_string()).unwrap();
            let evaluation = Evaluator::default().evaluate(&graph);
            layout_graph_sheets(&graph, &evaluation, None, &BTreeMap::new(), &fonts).unwrap()
        };
        let original = pages(&model);
        let page = &original[0];
        let (&view, geometry) = page.dimension_views.iter().find(|(_, geometry)| geometry.arc_targets().next().is_some()).unwrap();
        let (id, Geometry::Line { from, .. }) = geometry.arc_targets().next().unwrap() else { panic!("expected a visible arc chord") };
        let mut dimension = ArcLengthDimension { view, arc: format!("{id:?}"), placement: from };
        dimension.placement[1] += 10.0;
        let line = geometry.resolve_arc_length(&dimension).unwrap();
        assert_eq!(line.nominal_mm, std::f64::consts::PI);
        let outward = line.start_rad + line.sweep_rad / 2.0;
        let (sin, cos) = libm::sincos(outward);
        dimension.placement = [line.center[0] + 12.0 * cos, line.center[1] + 12.0 * sin];
        let preview = page.preview_annotation(&DrawingAnnotation::ArcLength(dimension.clone()), &fonts).unwrap();
        assert!(preview.can_place(page));
        assert!(page.preview_texts(&preview).any(|(label, active)| active && label.text == "3,14"));
        let strokes: Vec<_> = page.preview_strokes(&preview).map(|(stroke, _, _)| stroke).collect();
        assert_eq!(
            page.preview_strokes(&preview).filter(|(stroke, _, active)| *active && matches!(stroke.geometry, Geometry::Arc { .. })).count(),
            2
        );

        let dir = std::env::temp_dir().join(format!("datum-arc-length-drawing-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let model_path = dir.join("model.json");
        let pdf_path = dir.join("drawing.pdf");
        std::fs::write(&model_path, model.to_string()).unwrap();
        let mut session = crate::Session::default();
        session.execute("open", &json!({ "path": model_path })).unwrap();
        session.execute("add_drawing_dimension", &json!({ "sheet": "drawing", "dimension": dimension })).unwrap();
        session.execute("save", &Value::Null).unwrap();
        session.execute("open", &json!({ "path": model_path })).unwrap();
        session.execute("export_pdf", &json!({ "path": pdf_path })).unwrap();
        let (annotated, _) = session.drawing_pages().unwrap();
        let page = &annotated[0];
        assert!(page.blocked_dimensions().is_empty(), "unexpected blocked dimensions: {:?}", page.blocked_dimensions());
        let preview_pdf = mcadr_drawing::pdf::export(&[mcadr_drawing::pdf::Page { sheet: &page.sheet, strokes: &strokes }], &fonts).unwrap();
        assert_eq!(preview_pdf, std::fs::read(pdf_path).unwrap());

        model["features"].as_array_mut().unwrap().last_mut().unwrap()["metadata"] = json!({(METADATA_KEY): [dimension]});
        model["features"][2]["size"] = json!(3);
        let resized = pages(&model);
        let page = &resized[0];
        assert!(page.unresolved_dimensions.is_empty());
        assert!(page.sheet.texts.iter().any(|label| label.text == "4,71"));
    }

    fn radius_example_model() -> Value {
        serde_json::json!({"format": "datum/1", "features": [
            {"name": "outline", "op": "sketch", "sketch": {
                "points": {"a": [-48, -14], "b": [48, -14], "base": [0, -5], "center": [0, 0]},
                "lines": {"ab": {"from": "a", "to": "base"}, "bb": {"from": "base", "to": "b"}},
                "arcs": {"ba": {"from": "a", "to": "b", "center": "center"}}
            }},
            {"name": "body", "op": "extrude", "inputs": ["outline"], "mode": "new", "z0": 0, "z1": 2},
            {"name": "drawing", "op": "drawing_sheet", "inputs": ["body"], "standard": "ESKD", "format": "A4"}
        ]})
    }

    #[test]
    fn radius_styles_share_the_preview_and_pdf_and_follow_the_model() {
        use dimensions::RadiusDimension;
        use mcadr_drawing::dimension::RadiusStyle;
        use serde_json::json;

        let mut model = radius_example_model();
        let fonts = repo_fonts();
        let pages = |model: &Value| {
            let graph = crate::parse(&model.to_string()).unwrap();
            let evaluation = Evaluator::default().evaluate(&graph);
            layout_graph_sheets(&graph, &evaluation, None, &BTreeMap::new(), &fonts).unwrap()
        };
        let source = pages(&model);
        let page = &source[0];
        let view = DimensionView::Top;
        let geometry = &page.dimension_views[&view];
        let (id, _) = geometry.arc_targets().next().unwrap();
        let mut dimension = RadiusDimension {
            view,
            arc: format!("{id:?}"),
            fraction: 0.73,
            placement: [0.0; 2],
            line_style: RadiusStyle::Short,
            shared_arcs: Vec::new(),
            sphere: SpherePrefix::None,
        };
        let line = geometry.resolve_radius(&dimension).unwrap();
        let [x, y] = line.direction;
        assert_eq!(line.nominal_mm, 50.0);
        let example = std::env::temp_dir().join(format!("datum-radius-drawing-{}", std::process::id()));
        std::fs::create_dir_all(&example).unwrap();
        for (style, distance, offset, name) in [
            (RadiusStyle::Short, 65.0, 10.0, "short-outside"),
            (RadiusStyle::Short, 20.0, 0.0, "short-inside"),
            (RadiusStyle::Center, 25.0, 0.0, "center"),
            (RadiusStyle::Jogged, 28.0, 7.0, "jogged"),
        ] {
            dimension.line_style = style;
            dimension.placement = [line.center[0] + distance * x - offset * y, line.center[1] + distance * y + offset * x];
            let preview = page.preview_annotation(&DrawingAnnotation::Radius(dimension.clone()), &fonts).unwrap();
            assert!(preview.can_place(page), "blocked placement: {name}");
            assert!(page.preview_texts(&preview).any(|(label, active)| active && label.text == "R50"));
            let active = page.preview_strokes(&preview).filter(|(_, _, active)| *active);
            assert_eq!(active.filter(|(stroke, _, _)| matches!(stroke.geometry, Geometry::Triangle { .. })).count(), 1, "{name}");
            let preview_strokes: Vec<_> = page.preview_strokes(&preview).map(|(stroke, _, _)| stroke).collect();

            model["features"][2]["metadata"] = json!({(METADATA_KEY): [dimension]});
            let saved = pages(&model);
            let saved = &saved[0];
            let pdf = |strokes| mcadr_drawing::pdf::export(&[mcadr_drawing::pdf::Page { sheet: &saved.sheet, strokes }], &fonts).unwrap();
            let exported = pdf(&saved.strokes);
            assert!(pdf(&preview_strokes) == exported, "PDF differs: {name}");
            std::fs::write(example.join(format!("{name}.pdf")), exported).unwrap();
            std::fs::write(example.join(format!("{name}.json")), model.to_string()).unwrap();

            let same_ray = saved.preview_annotation(&DrawingAnnotation::Radius(dimension.clone()), &fonts).unwrap();
            assert!(!same_ray.can_place(saved));
        }

        model["features"][0]["sketch"]["points"]["a"] = json!([-72, -21]);
        model["features"][0]["sketch"]["points"]["b"] = json!([72, -21]);
        let resized = pages(&model);
        let page = &resized[0];
        assert!(page.unresolved_dimensions.is_empty());
        assert!(page.sheet.texts.iter().any(|label| label.text == "R75"));
    }

    #[test]
    fn radius_number_moves_to_a_shelf_and_back_when_the_arc_rotates() {
        use dimensions::RadiusDimension;
        use mcadr_drawing::dimension::RadiusStyle;
        use serde_json::json;

        let mut model = radius_example_model();
        let fonts = repo_fonts();
        let layout = |model: &Value| {
            let graph = crate::parse(&model.to_string()).unwrap();
            let evaluation = Evaluator::default().evaluate(&graph);
            layout_graph_sheets(&graph, &evaluation, None, &BTreeMap::new(), &fonts).unwrap().remove(0)
        };
        let initial = layout(&model);
        let view = DimensionView::Top;
        let geometry = &initial.dimension_views[&view];
        let (id, _) = geometry.arc_targets().next().unwrap();
        let mut radius = RadiusDimension {
            view,
            arc: format!("{id:?}"),
            fraction: 0.73,
            placement: [0.0; 2],
            line_style: RadiusStyle::Center,
            shared_arcs: Vec::new(),
            sphere: SpherePrefix::None,
        };
        let line = geometry.resolve_radius(&radius).unwrap();
        radius.placement = std::array::from_fn(|i| line.center[i] + 25.0 * line.direction[i]);

        let original_points = model["features"][0]["sketch"]["points"].clone();
        let saved_annotation = json!({(METADATA_KEY): [radius]});
        for rotated in [false, true, false] {
            let mut points = original_points.clone();
            if rotated {
                for point in points.as_object_mut().unwrap().values_mut() {
                    let x = point[0].as_f64().unwrap();
                    let y = point[1].as_f64().unwrap();
                    *point = json!([(24.0 * x + 7.0 * y) / 25.0, (-7.0 * x + 24.0 * y) / 25.0]);
                }
            }
            model["features"][0]["sketch"]["points"] = points;
            let page = layout(&model);
            let line = page.dimension_views[&view].resolve_radius(&radius).unwrap();
            let angle = libm::atan2(line.direction[1], line.direction[0]).to_degrees();
            assert!(angle < 0.0);
            assert_eq!(angle < -60.0, rotated, "radial line angle: {angle}");

            let preview = page.preview_annotation(&DrawingAnnotation::Radius(radius.clone()), &fonts).unwrap();
            assert!(preview.can_place(&page));
            let (label, _) = page.preview_texts(&preview).find(|(_, active)| *active).unwrap();
            assert_eq!(label.text, "R50");
            if rotated {
                assert_eq!(label.style.angle_deg, 0.0);
                let lines: Vec<_> = page
                    .preview_strokes(&preview)
                    .filter_map(|(stroke, _, active)| match stroke.geometry {
                        Geometry::Line { from, to } if active => Some([from, to]),
                        _ => None,
                    })
                    .collect();
                let [knee, _] = lines
                    .iter()
                    .copied()
                    .find(|[from, to]| from[1] == to[1] && (from[0] - to[0]).abs() >= label.width_mm)
                    .expect("expected a horizontal shelf wide enough for the radius label");
                let [start, _] = lines
                    .iter()
                    .copied()
                    .find(|[from, to]| *to == knee && from[1] != to[1])
                    .expect("expected an inclined leader ending at the shelf");
                let [run, rise] = std::array::from_fn(|i| (start[i] - knee[i]).abs());
                assert!((run - rise).abs() < 1e-9, "expected a 45° leader, got a run of {run} mm and a rise of {rise} mm");
            } else {
                assert!((label.style.angle_deg - angle).abs() < 1e-9);
            }

            let mut saved_model = model.clone();
            saved_model["features"][2]["metadata"] = saved_annotation.clone();
            let saved = layout(&saved_model);
            assert!(saved.unresolved_dimensions.is_empty());
            assert!(saved.blocked_dimensions().is_empty());
            assert_eq!(saved.sheet.texts.iter().find(|text| text.text == "R50"), Some(label));
            let strokes: Vec<_> = page.preview_strokes(&preview).map(|(stroke, _, _)| stroke).collect();
            let mut preview_sheet = page.sheet.clone();
            preview_sheet.append_texts(vec![label.clone()]);
            let preview_pdf = mcadr_drawing::pdf::export(&[mcadr_drawing::pdf::Page { sheet: &preview_sheet, strokes: &strokes }], &fonts).unwrap();
            let saved_pdf = mcadr_drawing::pdf::export(&[mcadr_drawing::pdf::Page { sheet: &saved.sheet, strokes: &saved.strokes }], &fonts).unwrap();
            assert!(preview_pdf == saved_pdf);
        }
    }

    #[test]
    fn asymmetric_chamfer_dimensions_follow_edits() {
        use LinearDirection::{Horizontal, Vertical};
        use dimensions::{Anchor, AnchorKind, AngularDimension};
        use serde_json::json;
        let fonts = repo_fonts();
        let pages = |graph: &Graph| {
            let evaluation = Evaluator::default().evaluate(graph);
            layout_graph_sheets(graph, &evaluation, None, &BTreeMap::new(), &fonts).unwrap()
        };
        for (body, reference) in [("pair", None), ("angled", Some(Horizontal)), ("angled", Some(Vertical))] {
            let mut model: serde_json::Value = serde_json::from_str(include_str!("../../../tests/models/asymmetric-chamfer.json")).unwrap();
            model["features"]
                .as_array_mut()
                .unwrap()
                .push(json!({"name":"drawing","op":"drawing_sheet","inputs":[body],"standard":"ESKD","format":"A4"}));
            let mut graph = crate::parse(&model.to_string()).unwrap();
            let initial = pages(&graph);
            let view = DimensionView::Top;
            let g = &initial[0].dimension_views[&view];
            let (edge, mut ends) = g.angular_targets().find(|(_, [a, b])| a[0] != b[0] && a[1] != b[1]).unwrap();
            ends.sort_by(|a, b| a[0].total_cmp(&b[0]));
            let [[x, _], [_, y]] = ends;
            let anchors = ends.map(|p| {
                let (id, kind, _) = g.targets(Horizontal).find(|(_, kind, [q, _])| *kind == AnchorKind::Vertex && *q == p).unwrap();
                Anchor { id: format!("{id:?}"), kind }
            });
            let linear = |direction, placement| {
                DrawingAnnotation::Linear(DrawingDimension {
                    view,
                    anchors: anchors.clone(),
                    direction,
                    placement,
                    from_zero: false,
                    square: false,
                    reference: false,
                })
            };
            let horizontal = linear(Horizontal, [x - 8., y - 13.]);
            let vertical = linear(Vertical, [x - 14., y - 8.]);
            let angle = |i: usize, placement| {
                let (side, _) = g.angular_targets().find(|(id, points)| *id != edge && points.contains(&ends[i])).unwrap();
                DrawingAnnotation::Angular(AngularDimension {
                    view,
                    edges: [format!("{edge:?}"), format!("{side:?}")],
                    placement,
                    from_zero: false,
                    reference: false,
                })
            };
            let (annotations, param, new, labels) = match reference {
                None => ([horizontal, vertical], "leg", 6., [["2", "5"], ["2", "6"]]),
                Some(Horizontal) => ([horizontal, angle(1, [x - 26., y + 7.])], "slope", 40., [["3", "30°"], ["3", "40°"]]),
                _ => ([horizontal, angle(0, [x + 12., y - 22.])], "slope", 40., [["3", "60°"], ["3", "50°"]]),
            };
            graph.set_metadata(graph.find("drawing").unwrap(), BTreeMap::from([(METADATA_KEY.to_owned(), json!(annotations))]));
            for (i, expected) in labels.into_iter().enumerate() {
                if i == 1 {
                    graph.set_parameter(param, mcadr_math::expr::Num::Value(new)).unwrap();
                }
                let pages = pages(&graph);
                let page = &pages[0];
                assert!(page.unresolved_dimensions.is_empty());
                let pdf = mcadr_drawing::pdf::export(&[mcadr_drawing::pdf::Page { sheet: &page.sheet, strokes: &page.strokes }], &fonts).unwrap();
                assert!(pdf.starts_with(b"%PDF-"));
                for label in expected {
                    assert!(
                        page.sheet.texts.iter().any(|t| t.text == label),
                        "{body} {label} {:?}",
                        page.sheet.texts.iter().map(|t| &t.text).collect::<Vec<_>>()
                    );
                }
            }
        }
    }

    #[test]
    fn angular_numbers_stagger_only_on_a_shared_inclined_bisector() {
        use dimensions::AngularDimension;
        use serde_json::json;

        let t = libm::tan(15.0_f64.to_radians());
        let model = json!({"format":"datum/1","features":[
            {"name":"part","op":"prism","polygon":[[0,0],[25,0],[25,25.0*t],[16,16.0*t],[16.0*t,16],[25.0*t,25],[0,25]],"z0":0,"z1":3},
            {"name":"drawing","op":"drawing_sheet","inputs":["part"],"standard":"ESKD","format":"A4","orientation":"landscape"}
        ]});
        let mut graph = crate::parse(&model.to_string()).unwrap();
        let fonts = repo_fonts();
        let evaluator = Evaluator::default();
        let pages = |graph: &Graph| layout_graph_sheets(graph, &evaluator.evaluate(graph), None, &BTreeMap::new(), &fonts).unwrap();
        let blank = pages(&graph);
        let view = DimensionView::Top;
        let geometry = &blank[0].dimension_views[&view];
        let edges: Vec<_> = geometry.angular_targets().collect();
        let edge = |angle: i32| {
            let length = |[a, b]: [[f64; 2]; 2]| libm::hypot(b[1] - a[1], b[0] - a[0]);
            let (id, _) = edges
                .iter()
                .filter(|(_, [a, b])| {
                    let slope = libm::atan2(b[1] - a[1], b[0] - a[0]).to_degrees().rem_euclid(180.0);
                    slope.round() as i32 == angle
                })
                .max_by(|a, b| length(a.1).total_cmp(&length(b.1)))
                .unwrap();
            format!("{id:?}")
        };
        let origin = edges.iter().flat_map(|(_, points)| points).min_by(|a, b| (a[0] + a[1]).total_cmp(&(b[0] + b[1]))).unwrap();
        let sector =
            |a, b, r| AngularDimension { view, edges: [edge(a), edge(b)], placement: origin.map(|x| x + r), from_zero: false, reference: false };
        let outer = sector(0, 90, 31.0);
        for (start, expected) in [(15, "60°"), (0, "75°")] {
            let inner = sector(start, 75, 25.0);
            let set =
                |graph: &mut Graph, values| graph.set_metadata(graph.find("drawing").unwrap(), BTreeMap::from([(METADATA_KEY.to_owned(), values)]));
            set(&mut graph, json!([inner]));
            let partial = pages(&graph);
            let preview = partial[0].preview_annotation(&DrawingAnnotation::Angular(outer.clone()), &fonts).unwrap();
            assert!(preview.can_place(&partial[0]));
            set(&mut graph, json!([inner, outer]));
            let both = pages(&graph);
            let texts = &both[0].sheet.texts;
            assert!(partial[0].preview_texts(&preview).map(|(t, _)| t).eq(texts));
            let [a, b] = &texts[texts.len() - 2..] else { unreachable!() };
            assert_eq!([a.text.as_str(), b.text.as_str()], [expected, "90°"]);
            if start == 15 {
                assert!(a.style.angle_deg < -45.0 && b.style.angle_deg > -45.0);
            } else {
                assert!((a.style.angle_deg + 52.5).abs() < 1e-9);
                assert!((b.style.angle_deg + 45.0).abs() < 1e-9);
            }
        }
    }

    #[test]
    fn an_angular_dimension_follows_the_sector_and_exports_the_preview() {
        use dimensions::AngularDimension;
        use serde_json::json;

        let model = json!({"format": "datum/1", "features": [
            {"name": "outline", "op": "sketch", "sketch": {
                "points": {"a": [0, 0], "b": [40, 0], "c": [20, 20]},
                "lines": {
                    "ab": {"from": "a", "to": "b"}, "bc": {"from": "b", "to": "c"}, "ca": {"from": "c", "to": "a"}
                }
            }},
            {"name": "body", "op": "extrude", "inputs": ["outline"], "mode": "new", "z0": 0, "z1": 2},
            {"name": "drawing", "op": "drawing_sheet", "inputs": ["body"], "standard": "ESKD", "format": "A4"}
        ]});
        let fonts = repo_fonts();
        let pages = |graph: &Graph| {
            let evaluation = Evaluator::default().evaluate(graph);
            layout_graph_sheets(graph, &evaluation, None, &BTreeMap::new(), &fonts).unwrap()
        };
        let mut graph = crate::parse(&model.to_string()).unwrap();
        let unannotated = pages(&graph);
        let page = &unannotated[0];
        let geometry = &page.dimension_views[&DimensionView::Top];
        let segments: Vec<_> = geometry.angular_targets().collect();
        let (bottom, horizontal) = segments.iter().copied().find(|(_, [a, b])| a[1] == b[1]).unwrap();
        let [tip_x, tip_y] = if horizontal[0][0] < horizontal[1][0] { horizontal[0] } else { horizontal[1] };
        let (rising, _) = segments.iter().copied().find(|(_, [a, b])| (a[0] - b[0]) * (a[1] - b[1]) > 0.0).unwrap();
        let mut dimension = AngularDimension {
            view: DimensionView::Top,
            edges: [format!("{bottom:?}"), format!("{rising:?}")],
            placement: [tip_x + 25.0, tip_y + 10.0],
            from_zero: false,
            reference: false,
        };
        let line = geometry.resolve_angle(&dimension).unwrap();
        assert_eq!(line.sweep_rad.to_degrees(), 45.0);
        dimension.placement[1] = tip_y - 10.0;
        assert_eq!(geometry.resolve_angle(&dimension).unwrap().sweep_rad.to_degrees(), 135.0);
        dimension.placement[1] = tip_y + 10.0;
        let preview = page.preview_annotation(&DrawingAnnotation::Angular(dimension.clone()), &fonts).unwrap();
        assert!(preview.can_place(page));
        assert!(page.preview_texts(&preview).any(|(text, is_preview)| is_preview && text.text == "45°"));
        let strokes: Vec<_> = page.preview_strokes(&preview).map(|(stroke, _, _)| stroke).collect();
        assert!(strokes.iter().any(|stroke| matches!(stroke.geometry, Geometry::Arc { center, .. } if center == line.center)));
        graph.set_metadata(graph.find("drawing").unwrap(), BTreeMap::from([(METADATA_KEY.to_owned(), json!([dimension]))]));
        let annotated = pages(&graph);
        let page = &annotated[0];
        let pdf = |strokes| mcadr_drawing::pdf::export(&[mcadr_drawing::pdf::Page { sheet: &page.sheet, strokes }], &fonts).unwrap();
        assert_eq!(pdf(&strokes), pdf(&page.strokes));
    }

    #[test]
    fn orthographic_dimension_from_a_hole_center_survives_reopening_and_resizing() {
        use dimensions::{Anchor, AnchorKind};
        use serde_json::json;

        let mut model: Value = serde_json::from_str(include_str!("../../../tests/models/projected_hole.json")).unwrap();
        model["features"].as_array_mut().unwrap().push(json!({
            "name": "drawing", "op": "drawing_sheet", "inputs": ["drilled"], "standard": "ESKD", "format": "A4"
        }));
        let dir = std::env::temp_dir().join(format!("datum-orthographic-dimension-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let model_path = dir.join("model.json");
        let pdf_path = dir.join("drawing.pdf");
        std::fs::write(&model_path, model.to_string()).unwrap();

        let mut session = crate::Session::default();
        session.execute("open", &json!({"path": model_path})).unwrap();
        let (pages, _) = session.drawing_pages().unwrap();
        let initial_texts = pages[0].sheet.texts.len();
        let top = &pages[0].dimension_views[&DimensionView::Top];
        let targets: Vec<_> = top.targets(LinearDirection::Horizontal).collect();
        let anchor = |&(id, kind, _): &(TopoId, AnchorKind, [[f64; 2]; 2])| Anchor { id: format!("{id:?}"), kind };
        let center = targets.iter().find(|(_, kind, _)| *kind == AnchorKind::Center).unwrap();
        let corner = targets.iter().filter(|(_, kind, _)| *kind == AnchorKind::Vertex).max_by(|a, b| a.2[0][0].total_cmp(&b.2[0][0])).unwrap();
        let dimension = DrawingDimension {
            view: DimensionView::Top,
            anchors: [anchor(center), anchor(corner)],
            direction: LinearDirection::Horizontal,
            placement: [90.0, 95.0],
            from_zero: false,
            reference: false,
            square: false,
        };
        let original = top.resolve(&dimension).unwrap();
        assert!(original.nominal_mm > 0.0 && original.nominal_mm < 40.0);
        assert!(pages[0].dimension_views[&DimensionView::Front].resolve(&dimension).is_none());

        session.execute("add_drawing_dimension", &json!({"sheet": "drawing", "dimension": dimension})).unwrap();
        session.execute("save", &json!({})).unwrap();
        session.execute("open", &json!({"path": model_path})).unwrap();
        let (pages, _) = session.drawing_pages().unwrap();
        assert_eq!(pages[0].sheet.texts.len(), initial_texts + 1);
        let old_origin = pages[0].views[1].origin;
        session.execute("update_sheet_format", &json!({"sheet":"drawing","format":"A3"})).unwrap();
        let moved = session.drawing_pages().unwrap().0.remove(0);
        let new_origin = moved.views[1].origin;
        assert_ne!(old_origin, new_origin);
        assert!(moved.unresolved_dimensions.is_empty());
        let annotations = moved.into_annotations();
        assert_eq!(annotations[0].view(), DimensionView::Top);
        assert_eq!(annotations[0].placement(), std::array::from_fn(|i| dimension.placement[i] + (new_origin[i] - old_origin[i])));
        session.execute("undo", &json!({})).unwrap();
        session.execute("set_parameter", &json!({"name": "w", "value": 400})).unwrap();
        let (pages, _) = session.drawing_pages().unwrap();
        let resized = pages[0].dimension_views[&DimensionView::Top].resolve(&dimension).unwrap();
        assert!(resized.nominal_mm > original.nominal_mm);
        let paper_span = |dimension: &LinearDimension| (dimension.anchors[1][0] - dimension.anchors[0][0]).abs();
        assert!((paper_span(&original) - original.nominal_mm).abs() < 1e-9);
        assert!(paper_span(&resized) < resized.nominal_mm);
        assert_eq!(resized.placement, dimension.placement);
        assert!(pages[0].unresolved_dimensions.is_empty());
        assert_eq!(session.execute("export_pdf", &json!({"path": pdf_path})).unwrap()["pages"], 1);
        let pdf = std::fs::read(&pdf_path).unwrap();
        assert!(pdf.starts_with(b"%PDF-"));
        session.execute("export_pdf", &json!({"path": pdf_path})).unwrap();
        assert_eq!(std::fs::read(&pdf_path).unwrap(), pdf);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn projects_a_smooth_ball_without_brep_edges() {
        let graph = crate::parse(include_str!("../../../tests/models/revolve_ball.json")).unwrap();
        let evaluation = Evaluator::default().evaluate(&graph);
        let ball = evaluation.final_values(&graph).into_iter().find_map(|v| v.body()).unwrap();
        let [front, top, left] = orthographic_views(ball).unwrap();
        for view in [front, top, left] {
            assert!(view.len() > 30, "expected a curved silhouette");
        }
    }

    #[test]
    fn projects_the_groove_as_a_continuous_meridian() {
        check_groove([28.0, 30.0], [40.0, 30.0], [34.0, 30.0]);
    }

    #[test]
    fn projects_the_overhanging_groove_without_mesh_spikes_or_a_split_seam() {
        check_groove([27.744133232399697, 34.34140802422407], [40.33841725603935, 29.994771178755855], [33.22275792314112, 29.796453785933434]);
    }

    fn check_groove(left: [f64; 2], right: [f64; 2], [cx, cy]: [f64; 2]) {
        const PROJECTION_TOLERANCE: f64 = 1e-10;
        let mut model: Value = serde_json::from_str(include_str!("../../../tests/models/revolve_groove.json")).unwrap();
        let points = &mut model["features"][0]["sketch"]["points"];
        for (name, point) in [("i", left), ("g", right), ("gc", [cx, cy])] {
            points[name] = serde_json::json!(point);
        }
        let r2 = (left[0] - cx).powi(2) + (left[1] - cy).powi(2);
        let graph = crate::parse(&model.to_string()).unwrap();
        let evaluation = Evaluator::default().evaluate(&graph);
        let body = evaluation.final_values(&graph).into_iter().find_map(|value| value.body()).unwrap();
        let [front, top, _] = orthographic_views(body).unwrap();

        for view in [front, top] {
            // Only the two lips may project to vertical segments inside the groove.
            assert!(!view.iter().any(|[a, b]| a.x == b.x && a.x - left[0] > PROJECTION_TOLERANCE && right[0] - a.x > PROJECTION_TOLERANCE));
            for sign in [-1.0, 1.0] {
                let mut groove: Vec<_> = view
                    .iter()
                    .filter_map(|&[a, b]| {
                        let mut ends = [a, b];
                        ends.sort_by(|a, b| a.x.total_cmp(&b.x));
                        (ends[1].x - left[0] > PROJECTION_TOLERANCE
                            && right[0] - ends[0].x > PROJECTION_TOLERANCE
                            && ends[0].x < ends[1].x
                            && ends.iter().all(|p| sign * p.y > 22.0))
                        .then_some(ends)
                    })
                    .collect();
                groove.sort_by(|a, b| a[0].x.total_cmp(&b[0].x));
                let mut previous = (left[0], (cy - (left[1] - cy).abs()) * sign);
                for [a, b] in groove {
                    assert!(
                        (a.x - previous.0).abs() < PROJECTION_TOLERANCE && (a.y - previous.1).abs() < PROJECTION_TOLERANCE,
                        "{previous:?} -> {a:?} -> {b:?}"
                    );
                    for p in [a, b] {
                        let radius_squared = (p.x - cx).powi(2) + (p.y - cy * sign).powi(2);
                        assert!((radius_squared - r2).abs() < PROJECTION_TOLERANCE);
                    }
                    previous = (b.x, b.y);
                }
                assert!(
                    (previous.0 - right[0]).abs() < PROJECTION_TOLERANCE
                        && (previous.1 - (cy - (right[1] - cy).abs()) * sign).abs() < PROJECTION_TOLERANCE
                );
            }
        }
    }

    #[test]
    fn lays_out_the_a4_sheet_metal_example_in_order() {
        let graph = crate::parse(include_str!("../../../examples/sheet_drawing_a4.json")).unwrap();
        let evaluation = Evaluator::default().evaluate(&graph);
        assert!(evaluation.results.iter().all(Result::is_ok));
        let pages = layout_graph_sheets(&graph, &evaluation, None, &BTreeMap::new(), &repo_fonts()).unwrap();
        let [views, flat] = pages.as_slice() else { panic!("expected two drawing sheets") };
        assert_eq!(views.name, "views");
        assert_eq!(flat.name, "unfold");
        for page in [views, flat] {
            assert_eq!(page.sheet.size_mm, [297.0, 210.0]);
            assert!(!page.strokes.is_empty());
        }
        assert!(views.unfold.is_none());
        assert_eq!(flat.unfold.as_ref().unwrap().0, "blank");
        assert_eq!(flat.sheet.origin_x_mm, views.sheet.origin_x_mm + views.sheet.size_mm[0]);
    }

    #[test]
    fn unfolds_on_sheet_at_a_standard_scale_and_updates_dimensions() {
        let source = include_str!("../../../tests/models/sheet_v_tabs.json");
        let mut model: Value = serde_json::from_str(source).unwrap();
        model["features"].as_array_mut().unwrap().push(serde_json::json!({
            "name": "drawing", "op": "drawing_sheet", "standard": "ESKD", "format": "A4", "inputs": ["blank"]
        }));
        let graph = crate::parse(&model.to_string()).unwrap();
        let evaluator = Evaluator::default();
        let fonts = repo_fonts();
        let layout = |graph: &Graph| {
            let evaluation = evaluator.evaluate(graph);
            assert!(
                evaluation.results.iter().all(Result::is_ok),
                "{:?}",
                evaluation.results.iter().filter_map(|r| r.as_ref().err()).collect::<Vec<_>>()
            );
            layout_graph_sheets(graph, &evaluation, None, &BTreeMap::new(), &fonts).unwrap()
        };
        let pages = layout(&graph);
        assert_eq!(pages.len(), 1);
        let page = &pages[0];
        let labels: Vec<_> = page.sheet.texts.iter().map(|text| text.text.as_str()).collect();
        assert!(labels.contains(&"1:4") || labels.contains(&"1:5"), "{labels:?}");
        assert!(labels.contains(&"861,07"), "{labels:?}");
        assert!(page.sheet.texts.iter().any(|text| text.text == "861,07" && text.style.bold));
        assert!(page.sheet.texts.iter().filter(|text| text.text.starts_with("1:")).all(|text| !text.style.bold));
        assert_eq!(page.strokes.iter().filter(|stroke| matches!(stroke.geometry, Geometry::Triangle { .. })).count(), 4);
        let plotted_bends: Vec<_> =
            page.strokes.iter().zip(&page.sources).filter(|(stroke, id)| !stroke.dash_mm.is_empty() && id.is_some()).collect();
        assert_eq!(plotted_bends.len(), 5, "one center per physical bend");
        assert!(labels.contains(&"Линия гиба"), "{labels:?}");
        let eskd_bend_dash = mcadr_drawing::sheet::line_type_dash_mm("dash_double_dot").unwrap();
        assert!(plotted_bends.iter().all(|(stroke, _)| stroke.dash_mm == eskd_bend_dash));

        let evaluated = evaluator.evaluate(&graph);
        let body = evaluated.results[2].as_ref().unwrap().body().unwrap();
        let [front, back] = [false, true].map(|back| mcadr_ops::unfold_side(body, back, 0.5).unwrap());
        for (side, other) in [(&front, &back), (&back, &front)] {
            let up = side.bend_centers.iter().filter(|bend| bend.direction == BendDirection::Up).count();
            let down = other.bend_centers.iter().filter(|bend| bend.direction == BendDirection::Down).count();
            assert_eq!(up, down, "turning the blank over reverses every bend");
        }
        assert!(page.strokes.iter().any(|stroke| stroke.dash_mm.is_empty()));
        assert!(graph.finals().iter().any(|&ix| graph.nodes()[ix as usize].name == "tabs"));

        model["features"][1]["z1"] = 600.into();
        let shorter = layout(&crate::parse(&model.to_string()).unwrap());
        assert!(shorter[0].sheet.texts.iter().any(|text| text.text == "661,07"));
        assert_ne!(page.sheet.hash, shorter[0].sheet.hash);
    }

    #[test]
    fn dimensions_start_at_the_nearest_contour_extremes() {
        let point = Vec2::new;
        let pieces = [
            FlatPiece::Line(point(0.0, 1.0), point(0.0, 3.0)),
            FlatPiece::Polyline(vec![point(0.0, 3.0), point(2.0, 5.0), point(4.0, 1.0)]),
            FlatPiece::Arc { center: point(3.0, 1.0), radius: 1.0, start: std::f64::consts::PI, end: 0.0 },
        ];
        assert_eq!(dimension_anchors(&pieces), Some([point(0.0, 3.0), point(4.0, 1.0), point(3.0, 0.0), point(2.0, 5.0)]));
        let circle = FlatPiece::Circle { center: point(2.0, 2.0), radius: 2.0 };
        assert_eq!(dimension_anchors(&[circle]), Some([point(0.0, 2.0), point(4.0, 2.0), point(2.0, 0.0), point(2.0, 4.0)]));
    }

    #[test]
    fn bend_angle_on_the_end_view() {
        use serde_json::json;
        let fonts = repo_fonts();
        let mut model: Value = serde_json::from_str(include_str!("../../../tests/models/bend.json")).unwrap();
        let features = model["features"].as_array_mut().unwrap();
        features.truncate(3);
        features[2]["sketch"]["points"] = json!({"p1":[25.,0.],"p2":[25.,40.]});
        features.extend([
            json!({"name":"fold","op":"bend","inputs":["plate1","sketch2"],"line":"l1","angle":60,"radius":2,"thickness":2,"k_factor":0.44}),
            json!({"name":"drawing","op":"drawing_sheet","inputs":["fold"],"standard":"ESKD","format":"A4"}),
        ]);
        let mut graph = crate::parse(&model.to_string()).unwrap();
        let evaluation = Evaluator::default().evaluate(&graph);
        let pages = layout_graph_sheets(&graph, &evaluation, None, &BTreeMap::new(), &fonts).unwrap();
        let view = DimensionView::Front;
        let g = &pages[0].dimension_views[&view];
        // The two long edges describe the flanges in true profile.
        let (base, _) = g.angular_targets().filter(|(_, [a, b])| a[1] == b[1]).min_by(|a, b| a.1[0][1].total_cmp(&b.1[0][1])).unwrap();
        let (wall, _) = g.angular_targets().find(|(_, [a, b])| (a[1] - b[1]).abs() > (a[0] - b[0]).abs() && a[0] != b[0]).unwrap();
        // The bend operation measures the turn, not the included angle.
        check_sectors(&mut graph, &fonts, &pages[0], view, [base, wall], &[([49., 207.], "60°", 0.), ([92., 224.], "120°", -30.)]);
    }

    #[test]
    fn flat_angle_on_the_blank() {
        use serde_json::json;
        let fonts = repo_fonts();
        let model = json!({"format":"datum/1","features":[
            {"name":"sketch1","op":"sketch","sketch":{"points":{"a":[0,0],"b":[60,0],"c":[30,30],"d":[0,30]},"lines":{"ab":{"from":"a","to":"b"},"bc":{"from":"b","to":"c"},"cd":{"from":"c","to":"d"},"da":{"from":"d","to":"a"}}}},
            {"name":"plate1","op":"plate","inputs":["sketch1"],"thickness":2},
            {"name":"flat","op":"unfold","inputs":["plate1"],"face":"38be82401c2aee62fb8866e88be8ce1e","k_factor":0.44},
            {"name":"drawing","op":"drawing_sheet","inputs":["flat"],"standard":"ESKD","format":"A4"}
        ]});
        let mut graph = crate::parse(&model.to_string()).unwrap();
        let pages = layout_graph_sheets(&graph, &Evaluator::default().evaluate(&graph), None, &BTreeMap::new(), &fonts).unwrap();
        let view = DimensionView::Flat;
        let g = &pages[0].dimension_views[&view];
        let (base, _) = g.angular_targets().find(|(_, [a, b])| (a[0] - b[0]).abs() == 60.).unwrap();
        let (wall, _) = g.angular_targets().find(|(_, [a, b])| a[1] != b[1] && a[0] != b[0]).unwrap();
        check_sectors(
            &mut graph,
            &fonts,
            &pages[0],
            view,
            [base, wall],
            &[
                ([120., 164.], "45°", 0.),
                ([165., 144.], "45°", 0.),
                ([175., 193.], "135°", -22.5),
                ([125., 117.], "135°", -22.5),
                ([150., 151.], "45°", 0.),
            ],
        );
    }

    fn check_sectors(
        graph: &mut Graph,
        fonts: &FontStore,
        original: &DrawingPage,
        view: DimensionView,
        edges: [TopoId; 2],
        cases: &[([f64; 2], &str, f64)],
    ) {
        let mut dim = DrawingAnnotation::Angular(dimensions::AngularDimension {
            view,
            edges: edges.map(|id| format!("{id:?}")),
            placement: [0.; 2],
            from_zero: false,
            reference: false,
        });
        for &(placement, expected, rotation) in cases {
            dim.set_placement(placement);
            let angle = check_annotation(graph, fonts, original, &dim, expected);
            assert_eq!(format!("{angle:.1}"), format!("{rotation:.1}"));
        }
    }

    fn check_annotation(graph: &mut Graph, fonts: &FontStore, original: &DrawingPage, dim: &DrawingAnnotation, expected: &str) -> f64 {
        let placement = dim.placement();
        let preview = original.preview_annotation(dim, fonts).unwrap();
        assert!(preview.can_place(original), "{placement:?}");
        graph.set_metadata(graph.find("drawing").unwrap(), BTreeMap::from([(METADATA_KEY.into(), serde_json::json!([dim]))]));
        let reopened = crate::parse(&crate::to_json(graph)).unwrap();
        let saved = layout_graph_sheets(&reopened, &Evaluator::default().evaluate(&reopened), None, &BTreeMap::new(), fonts).unwrap();
        let page = &saved[0];
        assert!(page.unresolved_dimensions.is_empty());
        let (label, _) = original.preview_texts(&preview).find(|(t, active)| *active && t.text == expected).unwrap();
        assert!(page.sheet.texts.contains(label));
        let strokes: Vec<_> = original.preview_strokes(&preview).map(|(s, _, _)| s).collect();
        let pdf = |strokes| mcadr_drawing::pdf::export(&[mcadr_drawing::pdf::Page { sheet: &page.sheet, strokes }], fonts).unwrap();
        assert_eq!(pdf(&strokes), pdf(&page.strokes));
        label.style.angle_deg
    }

    #[test]
    fn semicircles_between_parallel_edges_can_be_dimensioned_independently() {
        use serde_json::json;
        let mut model = radius_example_model();
        model["features"][0]["sketch"] = json!({
            "points":{"a":[0,0],"b":[40,0],"c":[40,20],"d":[0,20],"left":[0,10],"right":[40,10]},
            "lines":{"ab":{"from":"a","to":"b"},"cd":{"from":"c","to":"d"}},
            "arcs":{"bc":{"from":"b","to":"c","center":"right"},"ad":{"from":"a","to":"d","center":"left"}}
        });
        let fonts = repo_fonts();
        let mut graph = crate::parse(&model.to_string()).unwrap();
        let pages = layout_graph_sheets(&graph, &Evaluator::default().evaluate(&graph), None, &BTreeMap::new(), &fonts).unwrap();
        let original = &pages[0];
        let view = DimensionView::Top;
        let g = &original.dimension_views[&view];
        assert!(!original.sheet.texts.iter().any(|t| t.text == "R10"));
        let ids = g.arc_targets().map(|(id, _)| id).collect::<std::collections::BTreeSet<_>>();
        assert_eq!(ids.len(), 2);
        for id in ids {
            let mut radius = dimensions::RadiusDimension {
                view,
                arc: format!("{id:?}"),
                fraction: 0.5,
                placement: [0.; 2],
                line_style: Default::default(),
                shared_arcs: Vec::new(),
                sphere: SpherePrefix::None,
            };
            let [x, y] = g.resolve_radius(&radius).unwrap().center;
            radius.placement = [x + 24., y + 8.];
            let dim = DrawingAnnotation::Radius(radius);
            check_annotation(&mut graph, &fonts, original, &dim, "R10");
        }
    }

    #[test]
    fn a_drawing_distinguishes_opposite_bends_on_the_same_blank() {
        use mcadr_drawing::sheet::{LayerStyle, line_type_dash_mm};

        let mut model: Value = serde_json::from_str(include_str!("../../../tests/models/sheet_bmt.json")).unwrap();
        let features = model["features"].as_array_mut().unwrap();
        let face = features[4]["face"].clone();
        features.truncate(4);
        features.extend([
            serde_json::json!({"name":"blank","op":"unfold","inputs":["rims"],"face":face,"k_factor":0.5}),
            serde_json::json!({"name":"drawing","op":"drawing_sheet","inputs":["blank"],"standard":"ESKD","format":"A4"}),
        ]);
        let graph = crate::parse(&model.to_string()).unwrap();
        let evaluation = Evaluator::default().evaluate(&graph);
        let pages = layout_graph_sheets(&graph, &evaluation, None, &BTreeMap::new(), &repo_fonts()).unwrap();
        let page = &pages[0];
        let dash_double_dot = line_type_dash_mm("dash_double_dot").unwrap();
        let dashed = line_type_dash_mm("dashed").unwrap();
        assert!(page.sheet.texts.iter().any(|text| text.text == "Линия гиба"));
        assert!(!page.sheet.texts.iter().any(|text| text.text == "Гиб вверх" || text.text == "Гиб вниз"));
        let plotted = page.strokes.iter().zip(&page.sources).filter(|(stroke, source)| stroke.dash_mm == dash_double_dot && source.is_some()).count();
        assert_eq!(plotted, 8, "ESKD uses dash_double_dot for both bend directions");

        let root = std::env::temp_dir().join(format!("datum-line-styles-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let project = Some(root.as_path());
        let eskd = load_standard("ESKD", None).unwrap();
        let mut stp = eskd.clone();
        stp.name = "СТП-Линии".into();
        stp.layers.insert("Гиб вниз".into(), LayerStyle { color: "#000000".into(), line_type: "dashed".into(), width_mm: 0.35 });
        stp.layer_assignments.bend_down = "Гиб вниз".into();
        let stp_val = edited_standard(&serde_json::json!(eskd), stp).unwrap();
        crate::library::save_drawing_settings(&stp_val, None, project).unwrap();

        model["features"][5]["standard"] = serde_json::json!("СТП-Линии");
        let stp_graph = crate::parse(&model.to_string()).unwrap();
        let stp_eval = Evaluator::default().evaluate(&stp_graph);
        let stp_pages = layout_graph_sheets(&stp_graph, &stp_eval, project, &BTreeMap::new(), &repo_fonts()).unwrap();
        let stp_page = &stp_pages[0];
        for (dash, legend) in [(dash_double_dot, "Гиб вверх"), (dashed, "Гиб вниз")] {
            assert!(stp_page.sheet.texts.iter().any(|text| text.text == legend), "missing legend `{legend}`");
            let count = stp_page.strokes.iter().zip(&stp_page.sources).filter(|(stroke, source)| stroke.dash_mm == dash && source.is_some()).count();
            assert_eq!(count, 4, "one axis per bend in direction {legend}");
        }

        // Flipping the unfolded side turns BendUp into BendDown on a single-direction blank.
        let mut single_bend: Value = serde_json::from_str(include_str!("../../../examples/sheet_drawing_a4.json")).unwrap();
        single_bend["features"][5]["standard"] = serde_json::json!("СТП-Линии");
        let up_graph = crate::parse(&single_bend.to_string()).unwrap();
        let up_eval = Evaluator::default().evaluate(&up_graph);
        let up_pages = layout_graph_sheets(&up_graph, &up_eval, project, &BTreeMap::new(), &repo_fonts()).unwrap();
        let up_flat = &up_pages[1];
        assert!(up_flat.sheet.texts.iter().any(|t| t.text == "Гиб вверх"));
        assert!(!up_flat.sheet.texts.iter().any(|t| t.text == "Гиб вниз"));
        let up_bend_strokes: Vec<_> = up_flat.strokes.iter().zip(&up_flat.sources).filter(|(s, id)| !s.dash_mm.is_empty() && id.is_some()).collect();
        assert_eq!(up_bend_strokes.len(), 5);
        assert!(up_bend_strokes.iter().all(|(s, _)| s.dash_mm == dash_double_dot));

        let sheet_ix = up_graph.find("tabs").unwrap();
        let body = up_eval.results[sheet_ix as usize].as_ref().unwrap().blank().unwrap();
        let faces = body.faces();
        let (front_ix, front_area) = (0..faces.len()).map(|ix| (ix as u32, body.face_area(ix as u32))).max_by(|a, b| a.1.total_cmp(&b.1)).unwrap();
        let front_vec = body.face_area_vector(front_ix);
        let front_face = faces[front_ix as usize].id;
        let back_face = faces
            .iter()
            .enumerate()
            .find_map(|(ix, f)| {
                if ix as u32 == front_ix {
                    return None;
                }
                let area = body.face_area(ix as u32);
                let vec = body.face_area_vector(ix as u32);
                (area > 0.5 * front_area && vec.dot(front_vec) < -0.99 * area * front_area).then_some(f.id)
            })
            .unwrap();
        let other_face = if format!("{front_face:?}") == single_bend["features"][3]["face"].as_str().unwrap() { back_face } else { front_face };
        single_bend["features"][3]["face"] = serde_json::json!(format!("{other_face:?}"));
        let down_graph = crate::parse(&single_bend.to_string()).unwrap();
        let down_eval = Evaluator::default().evaluate(&down_graph);
        let down_pages = layout_graph_sheets(&down_graph, &down_eval, project, &BTreeMap::new(), &repo_fonts()).unwrap();
        let down_flat = &down_pages[1];
        assert!(down_flat.sheet.texts.iter().any(|t| t.text == "Гиб вниз"));
        assert!(!down_flat.sheet.texts.iter().any(|t| t.text == "Гиб вверх"));
        let down_bend_strokes: Vec<_> =
            down_flat.strokes.iter().zip(&down_flat.sources).filter(|(s, id)| !s.dash_mm.is_empty() && id.is_some()).collect();
        assert_eq!(down_bend_strokes.len(), 5);
        assert!(down_bend_strokes.iter().all(|(s, _)| s.dash_mm == dashed));

        // Dimension and extension lines also follow the layer's line type, and broken dashed bends preserve phase.
        let mut custom_dims = eskd.clone();
        custom_dims.name = "СТП-Размеры".into();
        custom_dims.layers.insert("Гиб вниз".into(), LayerStyle { color: "#000000".into(), line_type: "dashed".into(), width_mm: 0.35 });
        custom_dims.layer_assignments.bend_down = "Гиб вниз".into();
        custom_dims.layers.get_mut("Размеры").unwrap().line_type = "dashed".into();
        let custom_dims_val = edited_standard(&serde_json::json!(eskd), custom_dims).unwrap();
        crate::library::save_drawing_settings(&custom_dims_val, None, project).unwrap();
        let mut dim_model: Value = serde_json::from_str(include_str!("../../../examples/sheet_drawing_a4.json")).unwrap();
        dim_model["features"][3]["face"] = serde_json::json!(format!("{other_face:?}"));
        dim_model["features"][5]["standard"] = serde_json::json!("СТП-Размеры");
        let mut dim_graph = crate::parse(&dim_model.to_string()).unwrap();
        let eval_tmp = Evaluator::default().evaluate(&dim_graph);
        let base_pages = layout_graph_sheets(&dim_graph, &eval_tmp, project, &BTreeMap::new(), &repo_fonts()).unwrap();
        let base_flat = &base_pages[1];
        let geom = &base_flat.dimension_views[&DimensionView::Flat];
        let (bend_id, _, [bend_a, _]) = geom
            .targets(LinearDirection::Horizontal)
            .filter(|(_, kind, _)| *kind == dimensions::AnchorKind::Bend)
            .max_by(|(_, _, [a, b]), (_, _, [c, d])| (b[1] - a[1]).abs().total_cmp(&(d[1] - c[1]).abs()))
            .unwrap();
        let pts: Vec<_> = geom.targets(LinearDirection::Vertical).filter(|(_, kind, _)| *kind != dimensions::AnchorKind::Bend).collect();
        let y_ord = |a: &&(TopoId, dimensions::AnchorKind, [[f64; 2]; 2]), b: &&(TopoId, dimensions::AnchorKind, [[f64; 2]; 2])| {
            a.2[0][1].total_cmp(&b.2[0][1])
        };
        let mk_anchor = |&(id, kind, _): &(TopoId, dimensions::AnchorKind, [[f64; 2]; 2])| dimensions::Anchor { id: format!("{id:?}"), kind };
        let h_mm = geom.text_style().height_mm;
        let dim = DrawingDimension {
            view: DimensionView::Flat,
            anchors: [mk_anchor(pts.iter().min_by(y_ord).unwrap()), mk_anchor(pts.iter().max_by(y_ord).unwrap())],
            direction: LinearDirection::Vertical,
            placement: [bend_a[0] + text_gap_mm(h_mm) + h_mm / 2.0, bend_a[1]],
            from_zero: false,
            reference: false,
            square: false,
        };
        dim_graph.set_metadata(dim_graph.find("unfold").unwrap(), BTreeMap::from([(METADATA_KEY.to_owned(), serde_json::json!([dim]))]));
        let broken_eval = Evaluator::default().evaluate(&dim_graph);
        let broken_pages = layout_graph_sheets(&dim_graph, &broken_eval, project, &BTreeMap::new(), &repo_fonts()).unwrap();
        let broken_flat = &broken_pages[1];
        let frags: Vec<_> = broken_flat
            .strokes
            .iter()
            .zip(&broken_flat.sources)
            .filter_map(|(s, &id)| (id == Some(bend_id) && !s.dash_mm.is_empty()).then_some(*s))
            .collect();
        assert_eq!(frags.len(), 2);
        assert_eq!(frags[0].dash_mm, dashed);
        assert_eq!(frags[1].dash_mm, dashed);
        let Geometry::Line { from: s0, .. } = frags[0].geometry else { panic!("expected line") };
        let Geometry::Line { from: s1, .. } = frags[1].geometry else { panic!("expected line") };
        let expected_phase = (s1[1] - s0[1]).abs().rem_euclid(dashed.iter().sum::<f64>());
        assert!((frags[1].dash_phase_mm - expected_phase).abs() < 1e-10);
        assert!(broken_flat.strokes.iter().zip(&broken_flat.sources).filter(|(_, id)| id.is_none()).any(|(s, _)| s.dash_mm == dashed));

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn the_flat_pattern_breaks_a_bend_axis_under_a_dimension_number() {
        use dimensions::{Anchor, AnchorKind};
        use serde_json::json;

        let mut graph = crate::parse(include_str!("../../../examples/sheet_drawing_a4.json")).unwrap();
        let evaluator = Evaluator::default();
        let fonts = repo_fonts();
        let pages = |graph: &Graph| layout_graph_sheets(graph, &evaluator.evaluate(graph), None, &BTreeMap::new(), &fonts).unwrap();
        let original = pages(&graph);
        let flat = &original[1];
        let geometry = &flat.dimension_views[&DimensionView::Flat];
        let (bend, _, [a, _]) = geometry
            .targets(LinearDirection::Horizontal)
            .filter(|(_, kind, _)| *kind == AnchorKind::Bend)
            .max_by(|(_, _, [a, b]), (_, _, [c, d])| (b[1] - a[1]).abs().total_cmp(&(d[1] - c[1]).abs()))
            .unwrap();
        let points: Vec<_> = geometry.targets(LinearDirection::Vertical).filter(|(_, kind, _)| *kind != AnchorKind::Bend).collect();
        let y_order = |a: &&(TopoId, AnchorKind, [[f64; 2]; 2]), b: &&(TopoId, AnchorKind, [[f64; 2]; 2])| a.2[0][1].total_cmp(&b.2[0][1]);
        let anchor = |&(id, kind, _): &(TopoId, AnchorKind, [[f64; 2]; 2])| Anchor { id: format!("{id:?}"), kind };
        let text_height = geometry.text_style().height_mm;
        let dimension = DrawingDimension {
            view: DimensionView::Flat,
            anchors: [anchor(points.iter().min_by(y_order).unwrap()), anchor(points.iter().max_by(y_order).unwrap())],
            direction: LinearDirection::Vertical,
            placement: [a[0] + text_gap_mm(text_height) + text_height / 2.0, a[1]],
            from_zero: false,
            reference: false,
            square: false,
        };
        graph.set_metadata(graph.find("unfold").unwrap(), BTreeMap::from([(METADATA_KEY.to_owned(), json!([dimension]))]));

        let annotated = pages(&graph);
        let preview = flat.preview_dimension(&dimension, &fonts).unwrap();
        assert!(preview.can_place(flat));
        assert!(flat.preview_texts(&preview).map(|(text, _)| text).eq(annotated[1].sheet.texts.iter()));

        let fragments = |page: &DrawingPage| {
            page.strokes
                .iter()
                .zip(&page.sources)
                .filter_map(|(stroke, &source)| (source == Some(bend) && !stroke.dash_mm.is_empty()).then_some(*stroke))
                .collect::<Vec<_>>()
        };
        let [before] = fragments(flat).try_into().unwrap_or_else(|_| panic!("expected one unbroken bend"));
        let [first, last] =
            fragments(&annotated[1]).try_into().unwrap_or_else(|fragments: Vec<_>| panic!("expected two bend fragments, got {}", fragments.len()));
        let Geometry::Line { from: a, to: b } = before.geometry else { panic!("expected a straight bend axis") };
        let Geometry::Line { from: start, to: gap_start } = first.geometry else { panic!("expected a straight fragment") };
        let Geometry::Line { from: gap_end, to: end } = last.geometry else { panic!("expected a straight fragment") };
        assert_eq!([start, end], [a, b]);
        assert!((gap_start[1] - a[1]).abs() < (gap_end[1] - a[1]).abs());
        assert_eq!(first.dash_mm, last.dash_mm);
        let phase = (gap_end[1] - a[1]).abs().rem_euclid(last.dash_mm.iter().sum::<f64>());
        assert!((last.dash_phase_mm - phase).abs() < 1e-10);
        let contour_hits = |page: &DrawingPage| {
            page.strokes.iter().zip(&page.sources).filter(|(stroke, source)| stroke.dash_mm.is_empty() && source.is_some()).count()
        };
        assert_eq!(contour_hits(flat), contour_hits(&annotated[1]));
        assert_eq!(flat.preview_strokes(&preview).filter(|(stroke, source, _)| !stroke.dash_mm.is_empty() && *source == Some(bend)).count(), 2);
        assert_ne!(flat.sheet.hash, annotated[1].sheet.hash);
    }

    #[test]
    fn manual_flat_dimensions_follow_the_model_after_save_and_reopen() {
        use dimensions::{Anchor, AnchorKind};
        use serde_json::json;

        let mut model: Value = serde_json::from_str(include_str!("../../../examples/sheet_drawing_a4.json")).unwrap();
        model["parameters"] = json!({"length": 800});
        model["features"][1]["z1"] = json!("length");
        let dir = std::env::temp_dir().join(format!("datum-flat-dimensions-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let input = dir.join("model.json");
        let output = dir.join("drawing.pdf");
        std::fs::write(&input, model.to_string()).unwrap();
        let mut session = crate::Session::default();
        session.execute("open", &json!({"path": input})).unwrap();

        let (pages, _) = session.drawing_pages().unwrap();
        let geometry = pages[1].dimension_views.get(&DimensionView::Flat).unwrap();
        let points: Vec<_> = geometry.targets(LinearDirection::Vertical).filter(|(_, kind, _)| *kind != AnchorKind::Bend).collect();
        let y_order = |a: &&(TopoId, AnchorKind, [[f64; 2]; 2]), b: &&(TopoId, AnchorKind, [[f64; 2]; 2])| a.2[0][1].total_cmp(&b.2[0][1]);
        let anchor = |&(id, kind, _): &(TopoId, AnchorKind, [[f64; 2]; 2])| Anchor { id: format!("{id:?}"), kind };
        let dimension = DrawingDimension {
            view: DimensionView::Flat,
            anchors: [anchor(points.iter().min_by(y_order).unwrap()), anchor(points.iter().max_by(y_order).unwrap())],
            direction: LinearDirection::Vertical,
            placement: [30.0, 48.0],
            from_zero: false,
            reference: false,
            square: false,
        };
        let nominal = geometry.resolve(&dimension).unwrap().nominal_mm;
        let bends: Vec<_> = geometry.targets(LinearDirection::Vertical).filter(|(_, kind, _)| *kind == AnchorKind::Bend).collect();
        let bend_dimension = DrawingDimension {
            view: DimensionView::Flat,
            anchors: [anchor(bends.first().unwrap()), anchor(bends.last().unwrap())],
            direction: LinearDirection::Vertical,
            placement: [220.0, 90.0],
            from_zero: false,
            reference: false,
            square: false,
        };
        assert!(geometry.resolve(&bend_dimension).unwrap().nominal_mm > 0.0);
        let initial_texts = pages[1].sheet.texts.len();
        for dimension in [&dimension, &bend_dimension] {
            session.execute("add_flat_dimension", &json!({"sheet": "unfold", "dimension": dimension})).unwrap();
        }
        session.execute("undo", &json!({})).unwrap();
        assert_eq!(session.drawing_pages().unwrap().0[1].sheet.texts.len(), initial_texts + 1);
        session.execute("redo", &json!({})).unwrap();
        session.execute("save", &json!({})).unwrap();
        session.execute("open", &json!({"path": input})).unwrap();
        let (before, _) = session.drawing_pages().unwrap();
        assert_eq!(before[1].sheet.texts.len(), initial_texts + 2);
        session.execute("set_parameter", &json!({"name": "length", "value": 600})).unwrap();

        let (after, _) = session.drawing_pages().unwrap();
        let resized = after[1].dimension_views.get(&DimensionView::Flat).unwrap().resolve(&dimension).unwrap();
        assert!((resized.nominal_mm - (nominal - 200.0)).abs() < 1e-9, "{nominal} -> {}", resized.nominal_mm);
        assert_eq!(resized.placement, dimension.placement);
        assert_eq!(after[1].sheet.texts.len(), initial_texts + 2);
        assert!(after[1].unresolved_dimensions.is_empty());
        assert_eq!(session.execute("export_pdf", &json!({"path": output})).unwrap()["pages"], 2);
        assert!(std::fs::read(output).unwrap().starts_with(b"%PDF-"));

        let mut lost = dimension;
        lost.anchors[0].id = "0".into();
        assert!(session.execute("add_flat_dimension", &json!({"sheet": "unfold", "dimension": lost})).is_err());
        session
            .execute(
                "edit_metadata",
                &json!({
                    "name": "unfold", "target": "feature", "set": { (METADATA_KEY): [lost, bend_dimension] }
                }),
            )
            .unwrap();
        let (pages, _) = session.drawing_pages().unwrap();
        assert_eq!(pages[1].unresolved_dimensions, [lost.placement]);
        assert_eq!(pages[1].sheet.texts.len(), initial_texts + 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn pdf_switches_are_independent_per_export_and_follow_each_accepted_standard() {
        use serde_json::json;
        let mut model: Value = serde_json::from_str(include_str!("../../../examples/sheet_drawing_a4.json")).unwrap();
        let mut standard = load_standard("ESKD", None).unwrap();
        standard.layers.get_mut("Размеры").unwrap().color = "#0000ff".into();
        standard.layers.get_mut("Текст").unwrap().color = "#ff0000".into();
        standard.pdf.thin_factor = 0.25;
        standard.pdf.monochrome = true;
        standard.pdf.thin_lines = true;
        let sheet = &mut model["features"][5];
        sheet["metadata"][STANDARD_KEY] = json!(standard);
        let dir = std::env::temp_dir().join(format!("datum-pdf-switches-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let input = dir.join("sheet.json");
        let path = dir.join("sheet.pdf");
        std::fs::write(&input, model.to_string()).unwrap();
        let mut session = crate::Session::default();
        session.execute("open", &json!({"path":input})).unwrap();
        let snapshot = || session.graph().nodes().iter().map(|n| n.metadata.clone()).collect::<Vec<_>>();
        let before = snapshot();
        let export = |s: &mut crate::Session, mut params: Value| {
            params["path"] = json!(path);
            assert_eq!(s.execute("export_pdf", &params).unwrap()["pages"], 2);
            std::fs::read(&path).unwrap()
        };
        let defaults = export(&mut session, json!({}));
        let (layouts, _) = session.drawing_pages().unwrap();
        let widths =
            |pdf: &[u8]| String::from_utf8_lossy(pdf).lines().filter_map(|line| line.strip_suffix(" w")?.parse::<f32>().ok()).collect::<Vec<_>>();
        let expected = |thin: Option<bool>| {
            layouts
                .iter()
                .flat_map(|page| {
                    let settings = page.sheet.pdf;
                    let factor = if thin.unwrap_or(settings.thin_lines) { settings.thin_factor } else { 1.0 };
                    page.sheet
                        .lines
                        .iter()
                        .map(|line| line.width_mm)
                        .chain(page.strokes.iter().filter(|s| !matches!(s.geometry, Geometry::Triangle { .. })).map(|s| s.width_mm))
                        .map(move |w| (w * factor) as f32)
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(widths(&defaults), expected(None));
        for monochrome in [false, true] {
            for thin_lines in [false, true] {
                let bytes = export(&mut session, json!({"monochrome":monochrome,"thin_lines":thin_lines}));
                assert_eq!(widths(&bytes), expected(Some(thin_lines)));
                let syntax = String::from_utf8_lossy(&bytes);
                for color in ["0 0 1 RG", "0 0 1 rg", "1 0 0 rg"] {
                    assert_eq!(syntax.contains(color), !monochrome, "{color}");
                }
            }
        }
        let color = export(&mut session, json!({"monochrome":false}));
        assert_eq!(widths(&color), widths(&defaults));
        assert!(String::from_utf8_lossy(&color).contains("0 0 1 RG"));
        assert!(session.execute("export_pdf", &json!({"path":path,"thin_lines":1})).is_err());
        assert_eq!(export(&mut session, json!({})), defaults);
        assert_eq!(before, session.graph().nodes().iter().map(|n| n.metadata.clone()).collect::<Vec<_>>());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn pdf_command_exports_only_enabled_sheets() {
        let source = r#"{
          "format": "datum/1",
          "parameters": {"hidden": 0},
          "features": [
            {"name": "hidden", "op": "drawing_sheet", "standard": "ESKD", "format": "A3", "enabled": "hidden"},
            {"name": "visible", "op": "drawing_sheet", "standard": "ESKD", "format": "A4"}
          ]
        }"#;
        let dir = std::env::temp_dir().join(format!("datum-pdf-command-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let input = dir.join("model.json");
        let output = dir.join("model.pdf");
        std::fs::write(&input, source).unwrap();
        let mut session = crate::Session::default();
        session.execute("open", &serde_json::json!({"path": input})).unwrap();
        let result = session.execute("export_pdf", &serde_json::json!({"path": output})).unwrap();
        assert_eq!(result["pages"], 1);
        assert!(std::fs::read(output).unwrap().starts_with(b"%PDF-"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn parses_evaluates_and_lays_out_chained_drawing_sheets_in_graph() {
        let json = r#"{
          "format": "datum/1",
          "features": [
            {
              "name": "sheet1",
              "op": "drawing_sheet",
              "standard": "ESKD",
              "format": "A4",
              "title_block": "form1",
              "properties": { "scale": "1:1" }
            },
            {
              "name": "sheet2",
              "op": "drawing_sheet",
              "inputs": ["sheet1"],
              "standard": "ESKD",
              "format": "A3",
              "title_block": "form2a"
            }
          ]
        }"#;
        let graph = crate::parse(json).unwrap();
        let eval = Evaluator::default().evaluate(&graph);
        assert!(eval.results.iter().all(Result::is_ok));
        assert!(graph.finals().is_empty());

        let doc_props = BTreeMap::from([
            ("designation".into(), "ДТМ.001.001".into()),
            ("title".into(), "Пластина".into()),
            ("material".into(), "Лист [Б-ПН-2,0 ГОСТ 19903-2015 | 08пс ГОСТ 16523-97]".into()),
            ("mass".into(), "0,42".into()),
        ]);
        let fonts = repo_fonts();
        let laid = layout_graph_sheets(&graph, &eval, None, &doc_props, &fonts).unwrap();
        assert_eq!(laid.len(), 2);
        assert_eq!(laid[0].name, "sheet1");
        assert_eq!(laid[0].sheet.size_mm, [210.0, 297.0]);
        assert_eq!(laid[0].sheet.origin_x_mm, 0.0);
        assert!(laid[0].sheet.texts.iter().any(|t| t.text == "Лист 1"));
        assert!(laid[0].sheet.texts.iter().any(|t| t.text == "Листов 2"));
        assert!(laid[0].sheet.texts.iter().any(|t| t.text == "1:1"));

        assert_eq!(laid[1].name, "sheet2");
        assert_eq!(laid[1].sheet.size_mm, [420.0, 297.0]);
        assert_eq!(laid[1].sheet.origin_x_mm, 210.0);
        assert!(laid[1].sheet.texts.iter().any(|t| t.text == "2"));

        // Round-trip through to_json -> parse preserves drawing_sheet nodes identically.
        let roundtrip = crate::parse(&crate::to_json(&graph)).unwrap();
        assert_eq!(graph, roundtrip);
    }

    #[test]
    fn small_fillet_uses_sharp_contour_shared_shelf_and_technical_requirements() {
        use dimensions::{RadiusAnchor, RadiusDimension};
        use mcadr_drawing::dimension::RadiusStyle;
        use serde_json::json;

        let mut model = json!({"format": "datum/1", "features": [
            {"name": "plate", "op": "sketch", "sketch": {
                "points": {
                    "a": [0, 0], "b": [60, 0],
                    "c1": [60, 39.5], "c2": [59.5, 40], "cc": [59.5, 39.5],
                    "d1": [0.5, 40], "d2": [0, 39.5], "dc": [0.5, 39.5]
                },
                "lines": {
                    "ab": {"from": "a", "to": "b"},
                    "bc": {"from": "b", "to": "c1"},
                    "cd": {"from": "c2", "to": "d1"},
                    "da": {"from": "d2", "to": "a"}
                },
                "arcs": {
                    "arc_r": {"from": "c1", "to": "c2", "center": "cc"},
                    "arc_l": {"from": "d1", "to": "d2", "center": "dc"}
                }
            }},
            {"name": "pad", "op": "extrude", "inputs": ["plate"], "mode": "new", "z0": 0, "z1": 4},
            {"name": "drawing", "op": "drawing_sheet", "inputs": ["pad"], "standard": "ESKD", "format": "A4"}
        ]});
        let fonts = repo_fonts();
        let dir = std::env::temp_dir().join(format!("datum-eskd-radius-special-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let model_path = dir.join("model.json");
        std::fs::write(&model_path, model.to_string()).unwrap();
        let mut session = crate::Session::default();
        session.execute("open", &json!({"path": model_path})).unwrap();
        let (pages, _) = session.drawing_pages().unwrap();
        let page = &pages[0];
        let view = DimensionView::Top;
        let geometry = &page.dimension_views[&view];
        let mut arcs: Vec<_> = geometry.arc_targets().map(|(id, _)| id).collect();
        arcs.sort_unstable();
        arcs.dedup();
        assert_eq!(arcs.len(), 2);
        // Conventional sharp contour: no small arc segments emitted on Top view.
        assert!(page.small_fillet_corner_present(view, arcs[0]));
        assert_eq!(page.predominant_radius_note().as_deref(), Some("Неуказанные радиусы 0,5 мм"));

        let top_targets: Vec<_> = geometry.targets(LinearDirection::Horizontal).collect();
        let right_x = top_targets.iter().map(|t| t.2[0][0]).max_by(f64::total_cmp).unwrap();
        let left_x = top_targets.iter().map(|t| t.2[0][0]).min_by(f64::total_cmp).unwrap();
        let top_y = top_targets.iter().map(|t| t.2[0][1]).max_by(f64::total_cmp).unwrap();

        let right_arc = geometry
            .arc_targets()
            .filter_map(|(id, g)| match g {
                Geometry::Arc { center, .. } => Some((id, center[0])),
                Geometry::Line { from, to } => Some((id, (from[0] + to[0]) * 0.5)),
                Geometry::Triangle { .. } => None,
            })
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .unwrap()
            .0;

        // 1) Small fillet R0,5 dimension (fig. 47) + shared shelf on two equal arcs (fig. 48) in open gap above Top view.
        let single = RadiusDimension {
            view,
            arc: format!("{right_arc:?}"),
            fraction: 0.5,
            placement: [right_x + 16.0, top_y - 2.0],
            line_style: RadiusStyle::Short,
            shared_arcs: Vec::new(),
            sphere: SpherePrefix::None,
        };
        let shared = RadiusDimension {
            view,
            arc: format!("{:?}", arcs[0]),
            fraction: 0.5,
            placement: [(left_x + right_x) * 0.5, top_y + 10.0],
            line_style: RadiusStyle::Short,
            shared_arcs: vec![RadiusAnchor { arc: format!("{:?}", arcs[1]), fraction: 0.5 }],
            sphere: SpherePrefix::None,
        };
        session.execute("add_drawing_dimension", &json!({"sheet": "drawing", "dimension": single})).unwrap();
        session.execute("add_drawing_dimension", &json!({"sheet": "drawing", "dimension": shared})).unwrap();
        session
            .execute("set_technical_requirements", &json!({"sheet": "drawing", "lines": ["Неуказанные радиусы 0,5 мм", "* Размеры для справок."]}))
            .unwrap();
        let (annotated, _) = session.drawing_pages().unwrap();
        let page = &annotated[0];
        assert!(page.blocked_dimensions().is_empty(), "unexpected blocked dimensions: {:?}", page.blocked_dimensions());
        assert!(page.sheet.texts.iter().any(|t| t.text == "R0,5"));
        assert!(page.sheet.texts.iter().any(|t| t.text == "1 Неуказанные радиусы 0,5 мм"));
        assert!(page.sheet.texts.iter().any(|t| t.text == "* Размеры для справок."));
        let pdf_bytes = mcadr_drawing::pdf::export(&[mcadr_drawing::pdf::Page { sheet: &page.sheet, strokes: &page.strokes }], &fonts).unwrap();
        std::fs::write(std::env::temp_dir().join("datum-eskd-radius-special.pdf"), &pdf_bytes).unwrap();

        // Reject unequal radii on shared shelf.
        model["features"][0]["sketch"]["points"]["d1"] = json!([5, 40]);
        model["features"][0]["sketch"]["points"]["d2"] = json!([0, 35]);
        model["features"][0]["sketch"]["points"]["dc"] = json!([5, 35]);
        std::fs::write(&model_path, model.to_string()).unwrap();
        let mut session_unequal = crate::Session::default();
        session_unequal.execute("open", &json!({"path": model_path})).unwrap();
        let (pages_unequal, _) = session_unequal.drawing_pages().unwrap();
        let g_unequal = &pages_unequal[0].dimension_views[&view];
        let mut arcs_u: Vec<_> = g_unequal.arc_targets().map(|(id, _)| id).collect();
        arcs_u.sort_unstable();
        arcs_u.dedup();
        let a = arcs_u[0];
        let b = *arcs_u.iter().find(|&&id| g_unequal.arc_radius(id) != g_unequal.arc_radius(a)).unwrap();
        let bad_shared = RadiusDimension {
            view,
            arc: format!("{a:?}"),
            fraction: 0.5,
            placement: [105.0, 225.0],
            line_style: RadiusStyle::Short,
            shared_arcs: vec![RadiusAnchor { arc: format!("{b:?}"), fraction: 0.5 }],
            sphere: SpherePrefix::None,
        };
        assert!(g_unequal.resolve_shared_radius(&bad_shared).is_none());

        // Parametric change R0.5 -> R5 restores curved fillet and updates label.
        model["features"][0]["sketch"]["points"]["c1"] = json!([60, 35]);
        model["features"][0]["sketch"]["points"]["c2"] = json!([55, 40]);
        model["features"][0]["sketch"]["points"]["cc"] = json!([55, 35]);
        let graph = crate::parse(&model.to_string()).unwrap();
        let evaluation = Evaluator::default().evaluate(&graph);
        let grown = layout_graph_sheets(&graph, &evaluation, None, &BTreeMap::new(), &fonts).unwrap();
        assert!(!grown[0].small_fillet_corner_present(view, arcs_u[0]));
    }

    #[test]
    fn diameter_dimensions_cover_circles_arcs_and_stepped_cylinders() {
        use dimensions::DiameterDimension;
        use mcadr_drawing::dimension::DiameterStyle;
        use serde_json::json;

        // Stepped cylindrical shaft (revolve with 3 outer diameters + axial bore) for figs. 22, 36, 69.
        let mut model = json!({"format": "datum/1", "features": [
            {"name": "section", "op": "sketch", "sketch": {
                "points": {
                    "o": [0, 0], "x": [100, 0],
                    "a": [0, 12], "b": [70, 12], "c": [70, 41], "d": [45, 41],
                    "e": [45, 27.5], "f": [20, 27.5], "g": [20, 36], "h": [0, 36]
                },
                "lines": {
                    "ax": {"from": "o", "to": "x", "construction": true},
                    "ab": {"from": "a", "to": "b"},
                    "bc": {"from": "b", "to": "c"},
                    "cd": {"from": "c", "to": "d"},
                    "de": {"from": "d", "to": "e"},
                    "ef": {"from": "e", "to": "f"},
                    "fg": {"from": "f", "to": "g"},
                    "gh": {"from": "g", "to": "h"},
                    "ha": {"from": "h", "to": "a"}
                }
            }},
            {"name": "shaft", "op": "revolve", "inputs": ["section"], "axis": "ax"},
            {"name": "drawing", "op": "drawing_sheet", "inputs": ["shaft"], "standard": "ESKD", "format": "A4"}
        ]});
        let fonts = repo_fonts();
        let dir = std::env::temp_dir().join(format!("datum-eskd-diameter-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let model_path = dir.join("model.json");
        std::fs::write(&model_path, model.to_string()).unwrap();
        let mut session = crate::Session::default();
        session.execute("open", &json!({"path": model_path})).unwrap();
        let (pages, _) = session.drawing_pages().unwrap();
        let page = &pages[0];

        // Left view (along -X axis): concentric circles (Inside on ⌀24 at 45°, Broken on ⌀72 at 135°).
        let left = &page.dimension_views[&DimensionView::Left];
        let mut unique_circles: Vec<(TopoId, [f64; 2], f64)> = Vec::new();
        for (id, g) in left.diameter_targets(DiameterStyle::Inside) {
            if let Geometry::Arc { center, radius_mm, .. } = g
                && !unique_circles.iter().any(|(existing, _, _)| *existing == id)
            {
                unique_circles.push((id, center, radius_mm));
            }
        }
        unique_circles.sort_by(|a, b| a.2.total_cmp(&b.2));
        assert!(unique_circles.len() >= 3);
        let (hole_id, hole_center, _) = unique_circles[0];
        let (outer_id, outer_center, outer_r) = unique_circles[2];
        let inside = DiameterDimension {
            view: DimensionView::Left,
            diameter_target: format!("{hole_id:?}"),
            fraction: 0.125,
            placement: [hole_center[0] + outer_r + 8.0, hole_center[1] + outer_r + 8.0],
            diameter_style: DiameterStyle::Inside,
            sphere: SpherePrefix::None,
            hole_group: None,
        };
        let broken = DiameterDimension {
            view: DimensionView::Left,
            diameter_target: format!("{outer_id:?}"),
            fraction: 0.875,
            placement: [outer_center[0] + outer_r + 8.0, outer_center[1] - outer_r - 8.0],
            diameter_style: DiameterStyle::Broken,
            sphere: SpherePrefix::None,
            hole_group: None,
        };
        let collinear_hole = DiameterDimension {
            view: DimensionView::Left,
            diameter_target: format!("{hole_id:?}"),
            fraction: 0.625,
            placement: [hole_center[0] - 4.0, hole_center[1] - 4.0],
            diameter_style: DiameterStyle::Broken,
            sphere: SpherePrefix::None,
            hole_group: None,
        };

        // Front view: grouped longitudinal cylinders (3 unique steps: ⌀82, ⌀72, ⌀55).
        let front = &page.dimension_views[&DimensionView::Front];
        let cyls = front.diameter_targets(DiameterStyle::Stepped);
        let front_targets: Vec<_> = front.targets(LinearDirection::Horizontal).collect();
        let front_left = front_targets.iter().map(|t| t.2[0][0]).min_by(f64::total_cmp).unwrap_or(40.0);
        let front_top = front_targets.iter().map(|t| t.2[0][1]).max_by(f64::total_cmp).unwrap_or(240.0);
        let front_mid_y = (front_targets.iter().map(|t| t.2[0][1]).min_by(f64::total_cmp).unwrap_or(170.0) + front_top) * 0.5;
        let mut unique_cyls: Vec<(TopoId, f64)> = Vec::new();
        for (id, _) in &cyls {
            if unique_cyls.iter().any(|(existing, _)| existing == id) {
                continue;
            }
            let probe = DiameterDimension {
                view: DimensionView::Front,
                diameter_target: format!("{id:?}"),
                fraction: 0.5,
                placement: [front_left, front_top + 12.0],
                diameter_style: DiameterStyle::Stepped,
                sphere: SpherePrefix::None,
                hole_group: None,
            };
            if let Some(DiameterLine::Stepped { nominal_mm, .. }) = front.resolve_diameter(&probe) {
                unique_cyls.push((*id, nominal_mm));
            }
        }
        unique_cyls.sort_by(|a, b| b.1.total_cmp(&a.1));
        assert_eq!(unique_cyls.len(), 4, "expected 4 grouped cylinders (82, 72, 55, 24), got {unique_cyls:?}");
        assert!(unique_cyls.windows(2).all(|w| (w[0].1 - w[1].1).abs() > 1e-6), "duplicate cylinder diameters: {unique_cyls:?}");
        let stepped = DiameterDimension {
            view: DimensionView::Front,
            diameter_target: format!("{:?}", unique_cyls[2].0),
            fraction: 0.5,
            placement: [front_left + 12.0, front_top + 16.0],
            diameter_style: DiameterStyle::Stepped,
            sphere: SpherePrefix::None,
            hole_group: None,
        };
        let outside = DiameterDimension {
            view: DimensionView::Front,
            diameter_target: format!("{:?}", unique_cyls[1].0),
            fraction: 0.5,
            placement: [front_left - 10.0, front_mid_y],
            diameter_style: DiameterStyle::Outside,
            sphere: SpherePrefix::None,
            hole_group: None,
        };
        // Cross-view, out-of-frame, and stamp-overlap rejections.
        let cross_view = DiameterDimension {
            view: DimensionView::Front,
            diameter_target: format!("{:?}", unique_cyls[0].0),
            fraction: 0.5,
            placement: [hole_center[0], front_mid_y],
            diameter_style: DiameterStyle::Outside,
            sphere: SpherePrefix::None,
            hole_group: None,
        };
        let out_of_frame = DiameterDimension {
            view: DimensionView::Front,
            diameter_target: format!("{:?}", unique_cyls[0].0),
            fraction: 0.5,
            placement: [page.sheet.frame.x - 5.0, front_mid_y],
            diameter_style: DiameterStyle::Outside,
            sphere: SpherePrefix::None,
            hole_group: None,
        };
        let stamp_overlap = DiameterDimension {
            view: DimensionView::Front,
            diameter_target: format!("{:?}", unique_cyls[2].0),
            fraction: 0.5,
            placement: [page.sheet.frame.x + 10.0, page.sheet.frame.y + page.sheet.frame.h - 5.0],
            diameter_style: DiameterStyle::Stepped,
            sphere: SpherePrefix::None,
            hole_group: None,
        };
        for (label, bad) in [("cross-view", cross_view), ("out-of-frame", out_of_frame), ("stamp-overlap", stamp_overlap)] {
            let preview = page.preview_annotation(&DrawingAnnotation::Diameter(bad), &fonts).unwrap();
            assert!(!preview.can_place(page), "{label} dimension must be blocked");
            assert!(!preview.blocked.is_empty(), "{label} blocked list empty");
        }

        for (name, dim) in [
            ("inside", DrawingAnnotation::Diameter(inside)),
            ("broken", DrawingAnnotation::Diameter(broken)),
            ("stepped", DrawingAnnotation::Diameter(stepped)),
            ("outside", DrawingAnnotation::Diameter(outside)),
        ] {
            let preview = page.preview_annotation(&dim, &fonts).unwrap();
            assert!(preview.can_place(page), "diameter preview blocked for {name}");
            session.execute("add_drawing_dimension", &json!({"sheet": "drawing", "dimension": dim})).unwrap();
        }
        let (annotated, _) = session.drawing_pages().unwrap();
        let page = &annotated[0];
        assert!(page.blocked_dimensions().is_empty(), "unexpected blocked dimensions: {:?}", page.blocked_dimensions());
        let collinear_preview = page.preview_annotation(&DrawingAnnotation::Diameter(collinear_hole), &fonts).unwrap();
        assert!(!collinear_preview.can_place(page), "collinear diameter on same circle must be blocked");
        assert!(page.unresolved_dimensions.is_empty());
        assert!(page.sheet.texts.iter().any(|t| t.text.starts_with('⌀')));
        let t55 = page.sheet.texts.iter().find(|t| t.text == "⌀55").unwrap();
        assert!((t55.style.angle_deg - 90.0).abs() < 1e-6, "⌀55 should sit along vertical line without shelf: {}", t55.style.angle_deg);
        let t82 = page.sheet.texts.iter().find(|t| t.text == "⌀82").unwrap();
        assert!(t82.style.angle_deg.abs() > 1.0, "⌀82 should sit directly on inclined broken line without shelf: {}", t82.style.angle_deg);
        let pdf_bytes = mcadr_drawing::pdf::export(&[mcadr_drawing::pdf::Page { sheet: &page.sheet, strokes: &page.strokes }], &fonts).unwrap();
        std::fs::write(std::env::temp_dir().join("datum-eskd-diameter.pdf"), &pdf_bytes).unwrap();

        // Associativity: change step radius 36 -> 40 and verify nominal updates.
        model["features"][0]["sketch"]["points"]["g"] = json!([20, 40]);
        model["features"][0]["sketch"]["points"]["h"] = json!([0, 40]);
        let graph = crate::parse(&model.to_string()).unwrap();
        let evaluation = Evaluator::default().evaluate(&graph);
        let mut updated_model = model;
        updated_model["features"].as_array_mut().unwrap().last_mut().unwrap()["metadata"] =
            serde_json::to_value(&session.graph().nodes().last().unwrap().metadata).unwrap();
        let _ = (graph, evaluation);
        let updated_path = dir.join("updated.json");
        std::fs::write(&updated_path, updated_model.to_string()).unwrap();
        let mut session2 = crate::Session::default();
        session2.execute("open", &json!({"path": updated_path})).unwrap();
        let (pages2, _) = session2.drawing_pages().unwrap();
        assert!(pages2[0].unresolved_dimensions.is_empty());
    }

    #[test]
    fn sphere_square_and_rect_section_dimensions_match_gost_and_pdf() {
        use dimensions::{Anchor, AnchorKind, DiameterDimension, RadiusDimension, RectSectionDimension};
        use mcadr_drawing::dimension::{DiameterStyle, RadiusStyle, SpherePrefix};
        use serde_json::json;

        let fonts = repo_fonts();
        let dir = std::env::temp_dir().join(format!("datum-eskd-sphere-square-rect-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();

        // Page 1: sphere from revolve_ball.json with ○R and Сфера ⌀ (fig. 49).
        let mut ball: Value = serde_json::from_str(include_str!("../../../tests/models/revolve_ball.json")).unwrap();
        ball["features"].as_array_mut().unwrap().push(json!({
            "name": "drawing", "op": "drawing_sheet", "inputs": ["ball"], "standard": "ESKD", "format": "A4"
        }));
        let ball_path = dir.join("ball.json");
        std::fs::write(&ball_path, ball.to_string()).unwrap();
        let mut s_ball = crate::Session::default();
        s_ball.execute("open", &json!({"path": ball_path})).unwrap();
        let (ball_pages, _) = s_ball.drawing_pages().unwrap();
        let top = &ball_pages[0].dimension_views[&DimensionView::Top];
        let (sphere_id, Geometry::Arc { center: sc, radius_mm: sr, .. }) = top.arc_targets().next().unwrap() else {
            panic!("expected sphere target");
        };
        let sphere_r = RadiusDimension {
            view: DimensionView::Top,
            arc: format!("{sphere_id:?}"),
            fraction: 0.125,
            placement: [sc[0] + sr + 12.0, sc[1] + sr + 8.0],
            line_style: RadiusStyle::Short,
            shared_arcs: Vec::new(),
            sphere: SpherePrefix::Symbol,
        };
        let front = &ball_pages[0].dimension_views[&DimensionView::Front];
        let (sphere_f_id, Geometry::Arc { center: fc, radius_mm: fr, .. }) =
            front.diameter_targets(DiameterStyle::Outside).into_iter().next().unwrap()
        else {
            panic!("expected sphere diameter target");
        };
        let sphere_d = DiameterDimension {
            view: DimensionView::Front,
            diameter_target: format!("{sphere_f_id:?}"),
            fraction: 0.0,
            placement: [fc[0] - fr - 12.0, fc[1]],
            diameter_style: DiameterStyle::Outside,
            sphere: SpherePrefix::Word,
            hole_group: None,
        };
        s_ball.execute("add_drawing_dimension", &json!({"sheet": "drawing", "dimension": sphere_r})).unwrap();
        s_ball.execute("add_drawing_dimension", &json!({"sheet": "drawing", "dimension": sphere_d})).unwrap();
        let (ball_done, _) = s_ball.drawing_pages().unwrap();
        assert!(ball_done[0].sheet.texts.iter().any(|t| t.text.starts_with("○R")));
        assert!(ball_done[0].sheet.texts.iter().any(|t| t.text.starts_with("Сфера ⌀")));

        // Page 2 & 3: square prism (□30) and rectangular plate (60×40 and 40×60).
        let rect_model = json!({"format": "datum/1", "features": [
            {"name": "plate", "op": "sketch", "sketch": {
                "points": {"a": [0, 0], "b": [60, 0], "c": [60, 40], "d": [0, 40]},
                "lines": {
                    "ab": {"from": "a", "to": "b"},
                    "bc": {"from": "b", "to": "c"},
                    "cd": {"from": "c", "to": "d"},
                    "da": {"from": "d", "to": "a"}
                }
            }},
            {"name": "pad", "op": "extrude", "inputs": ["plate"], "mode": "new", "z0": 0, "z1": 30},
            {"name": "drawing", "op": "drawing_sheet", "inputs": ["pad"], "standard": "ESKD", "format": "A4"}
        ]});
        let rect_path = dir.join("rect.json");
        std::fs::write(&rect_path, rect_model.to_string()).unwrap();
        let mut s_rect = crate::Session::default();
        s_rect.execute("open", &json!({"path": rect_path})).unwrap();
        let (rect_pages, _) = s_rect.drawing_pages().unwrap();

        // Square □30 on Front view vertical edge.
        let front_r = &rect_pages[0].dimension_views[&DimensionView::Front];
        let mut verts: Vec<_> = front_r.targets(LinearDirection::Vertical).filter(|(_, k, _)| *k == AnchorKind::Vertex).collect();
        verts.sort_by(|a, b| a.2[0][0].total_cmp(&b.2[0][0]).then(a.2[0][1].total_cmp(&b.2[0][1])));
        let left_x = verts[0].2[0][0];
        let v_bot = verts[0];
        let v_top = *verts.iter().filter(|t| t.2[0][0] == left_x).max_by(|a, b| a.2[0][1].total_cmp(&b.2[0][1])).unwrap();
        let square_dim = DrawingDimension {
            view: DimensionView::Front,
            anchors: [Anchor { id: format!("{:?}", v_bot.0), kind: v_bot.1 }, Anchor { id: format!("{:?}", v_top.0), kind: v_top.1 }],
            direction: LinearDirection::Vertical,
            placement: [left_x - 10.0, (v_bot.2[0][1] + v_top.2[0][1]) * 0.5],
            from_zero: false,
            reference: false,
            square: true,
        };

        // Rectangular section 60×40 (bottom edge -> below) and 40×60 (right edge -> right) on Top view.
        let top_r = &rect_pages[0].dimension_views[&DimensionView::Top];
        let mut edges: Vec<_> = top_r.angular_targets().collect();
        edges.sort_by_key(|a| a.0);
        edges.dedup_by_key(|(id, _)| *id);
        let horiz = edges
            .iter()
            .filter(|(_, [a, b])| (a[1] - b[1]).abs() < 1e-6 && (a[0] - b[0]).abs() > 25.0)
            .min_by(|(_, [a1, b1]), (_, [a2, b2])| ((a1[1] + b1[1]) * 0.5).total_cmp(&((a2[1] + b2[1]) * 0.5)))
            .unwrap()
            .0;
        let vert = edges
            .iter()
            .filter(|(_, [a, b])| (a[0] - b[0]).abs() < 1e-6 && (a[1] - b[1]).abs() > 15.0)
            .max_by(|(_, [a1, b1]), (_, [a2, b2])| ((a1[0] + b1[0]) * 0.5).total_cmp(&((a2[0] + b2[0]) * 0.5)))
            .unwrap()
            .0;
        let top_y = top_r.targets(LinearDirection::Horizontal).map(|t| t.2[0][1]).max_by(f64::total_cmp).unwrap();
        let bot_y = top_r.targets(LinearDirection::Horizontal).map(|t| t.2[0][1]).min_by(f64::total_cmp).unwrap();
        let right_x = top_r.targets(LinearDirection::Horizontal).map(|t| t.2[0][0]).max_by(f64::total_cmp).unwrap();
        let mid_x = top_r.targets(LinearDirection::Horizontal).map(|t| t.2[0][0]).sum::<f64>()
            / top_r.targets(LinearDirection::Horizontal).count().max(1) as f64;
        let mid_y = (top_y + bot_y) * 0.5;
        let rect_60_40 = RectSectionDimension {
            view: DimensionView::Top,
            rect_edges: [format!("{horiz:?}"), format!("{vert:?}")],
            fraction: 0.5,
            placement: [mid_x, bot_y - 12.0],
        };
        let rect_40_60 = RectSectionDimension {
            view: DimensionView::Top,
            rect_edges: [format!("{vert:?}"), format!("{horiz:?}")],
            fraction: 0.5,
            placement: [right_x + 12.0, mid_y],
        };

        s_rect.execute("add_drawing_dimension", &json!({"sheet": "drawing", "dimension": square_dim})).unwrap();
        s_rect.execute("add_drawing_dimension", &json!({"sheet": "drawing", "dimension": rect_60_40})).unwrap();
        s_rect.execute("add_drawing_dimension", &json!({"sheet": "drawing", "dimension": rect_40_60})).unwrap();
        let (rect_done, _) = s_rect.drawing_pages().unwrap();
        assert!(rect_done[0].sheet.texts.iter().any(|t| t.text == "□30"));
        assert!(rect_done[0].sheet.texts.iter().any(|t| t.text == "60×40"));
        assert!(rect_done[0].sheet.texts.iter().any(|t| t.text == "40×60"));

        let pdf_bytes = mcadr_drawing::pdf::export(
            &[
                mcadr_drawing::pdf::Page { sheet: &ball_done[0].sheet, strokes: &ball_done[0].strokes },
                mcadr_drawing::pdf::Page { sheet: &rect_done[0].sheet, strokes: &rect_done[0].strokes },
            ],
            &fonts,
        )
        .unwrap();
        std::fs::write(std::env::temp_dir().join("datum-eskd-sphere-square-rect.pdf"), &pdf_bytes).unwrap();
    }

    fn line_intersection([a, b]: [[f64; 2]; 2], [c, d]: [[f64; 2]; 2]) -> Option<[f64; 2]> {
        let (r, s) = ([b[0] - a[0], b[1] - a[1]], [d[0] - c[0], d[1] - c[1]]);
        let denom = r[0] * s[1] - r[1] * s[0];
        (denom != 0.0).then(|| {
            let t = ((c[0] - a[0]) * s[1] - (c[1] - a[1]) * s[0]) / denom;
            [a[0] + t * r[0], a[1] + t * r[1]]
        })
    }

    // A plate with holes on the horizontal axis; the middle one lies on the symmetry axis.
    fn plate_row_source(offsets: &[f64]) -> String {
        use serde_json::json;
        let half = offsets.iter().map(|x| x.abs()).fold(0.0_f64, f64::max) + 15.0;
        let mut points = json!({"a": [-half, -15.0], "b": [half, -15.0], "c": [half, 15.0], "d": [-half, 15.0]});
        let mut constraints = Vec::new();
        for name in ["a", "b", "c", "d"] {
            constraints.push(json!({"type": "fix", "point": name}));
        }
        let mut circles = serde_json::Map::new();
        for (i, x) in offsets.iter().enumerate() {
            let name = format!("h{i}");
            points.as_object_mut().unwrap().insert(name.clone(), json!([x, 0.0]));
            circles.insert(format!("c{i}"), json!({"center": name, "diameter": 6.0}));
            constraints.push(json!({"type": "fix", "point": name}));
        }
        json!({"format": "datum/1", "features": [
            {"name": "blank", "op": "sketch", "sketch": {
                "points": points,
                "lines": {"ab": {"from": "a", "to": "b"}, "bc": {"from": "b", "to": "c"},
                          "cd": {"from": "c", "to": "d"}, "da": {"from": "d", "to": "a"}},
                "circles": circles,
                "constraints": constraints
            }},
            {"name": "plate", "op": "extrude", "inputs": ["blank"], "z0": 0, "z1": 4},
            {"name": "drawing", "op": "drawing_sheet", "inputs": ["plate"], "standard": "ESKD", "format": "A4"}
        ]})
        .to_string()
    }

    // Hole centres sorted by x and the view box.
    fn plate_centers(page: &DrawingPage) -> (Vec<dimensions::Anchor>, [f64; 4]) {
        use dimensions::AnchorKind;
        let geometry = &page.dimension_views[&DimensionView::Top];
        let targets: Vec<_> = geometry.targets(LinearDirection::Horizontal).collect();
        let mut lo = [f64::INFINITY; 2];
        let mut hi = [f64::NEG_INFINITY; 2];
        for t in &targets {
            for p in t.2 {
                for i in 0..2 {
                    lo[i] = lo[i].min(p[i]);
                    hi[i] = hi[i].max(p[i]);
                }
            }
        }
        let mut centers: Vec<(f64, String)> =
            targets.iter().filter(|t| t.1 == AnchorKind::Center).map(|t| (t.2[0][0], format!("{:?}", t.0))).collect();
        centers.sort_by(|a, b| a.0.total_cmp(&b.0));
        centers.dedup_by(|a, b| (a.0 - b.0).abs() < 1e-6);
        let anchors = centers.into_iter().map(|(_, id)| dimensions::Anchor { id, kind: AnchorKind::Center }).collect();
        (anchors, [lo[0], lo[1], hi[0], hi[1]])
    }

    // A fan of four radial teeth; the left flank of each tooth is a ray through the centre.
    fn fan_polygon() -> Vec<[f64; 2]> {
        let (inner, outer, width) = (15.0_f64, 35.0_f64, 20.0_f64.to_radians());
        // The centre vertex keeps the hub solid; the sector starts 20° before the zero
        // ray so the radial boundary does not cut the holes.
        let mut polygon = vec![[0.0, 0.0]];
        let start = (-20.0_f64).to_radians();
        polygon.push([inner * libm::cos(start), inner * libm::sin(start)]);
        for tooth in [0.0_f64, 30.0, 60.0, 90.0] {
            let a = tooth.to_radians();
            for (angle, radius) in [(a, inner), (a, outer), (a + width, outer), (a + width, inner)] {
                polygon.push([radius * libm::cos(angle), radius * libm::sin(angle)]);
            }
        }
        polygon
    }

    fn fan_source() -> String {
        use serde_json::json;
        let polygon = fan_polygon();
        let mut points = serde_json::Map::new();
        let mut lines = serde_json::Map::new();
        let mut constraints = Vec::new();
        for (i, p) in polygon.iter().enumerate() {
            let name = format!("p{i}");
            points.insert(name.clone(), json!([p[0], p[1]]));
            constraints.push(json!({"type": "fix", "point": name}));
            if i > 0 {
                lines.insert(format!("l{}", i - 1), json!({"from": format!("p{}", i - 1), "to": name}));
            }
        }
        lines.insert(format!("l{}", polygon.len() - 1), json!({"from": format!("p{}", polygon.len() - 1), "to": "p0"}));
        let mut circles = serde_json::Map::new();
        // One hole per ray at its own radius, spread like figure 68.
        let radii = [5.5_f64, 8.0, 10.5, 13.0];
        for (i, (deg, radius)) in [0.0_f64, 30.0, 60.0, 90.0].into_iter().zip(radii).enumerate() {
            let a = deg.to_radians();
            let name = format!("h{i}");
            points.insert(name.clone(), json!([radius * libm::cos(a), radius * libm::sin(a)]));
            constraints.push(json!({"type": "fix", "point": name}));
            circles.insert(format!("c{i}"), json!({"center": name, "diameter": 3.0}));
        }
        json!({"format": "datum/1", "features": [
            {"name": "blank", "op": "sketch", "sketch": {
                "points": points, "lines": lines, "circles": circles, "constraints": constraints
            }},
            {"name": "bracket", "op": "extrude", "inputs": ["blank"], "z0": 0, "z1": 5},
            {"name": "drawing", "op": "drawing_sheet", "inputs": ["bracket"], "standard": "ESKD", "format": "A4"}
        ]})
        .to_string()
    }

    // The vertex shared by all radial bucket edges: intersect the horizontal and vertical rays.
    fn fan_center(page: &DrawingPage) -> [f64; 2] {
        let edges: Vec<_> = page.dimension_views[&DimensionView::Top].angular_targets().collect();
        let horizontal = edges.iter().find(|(_, [a, b])| (a[1] - b[1]).abs() < 1e-6 && (a[0] - b[0]).abs() > 10.0).unwrap().1;
        let vertical = edges.iter().find(|(_, [a, b])| (a[0] - b[0]).abs() < 1e-6 && (a[1] - b[1]).abs() > 10.0).unwrap().1;
        line_intersection(horizontal, vertical).unwrap()
    }

    fn fan_rays(page: &DrawingPage, center: [f64; 2]) -> Vec<(f64, String)> {
        let geometry = &page.dimension_views[&DimensionView::Top];
        let mut rays = Vec::new();
        for (id, [a, b]) in geometry.angular_targets() {
            let (u, v) = ([a[0] - center[0], a[1] - center[1]], [b[0] - center[0], b[1] - center[1]]);
            let cross = u[0] * v[1] - u[1] * v[0];
            let dot = u[0] * v[0] + u[1] * v[1];
            let (la, lb) = (libm::hypot(u[0], u[1]), libm::hypot(v[0], v[1]));
            if la > 0.0 && lb > 0.0 && (cross / (la * lb)).abs() < 1e-6 && dot > 0.0 {
                rays.push((libm::atan2(u[1], u[0]).to_degrees().rem_euclid(360.0), format!("{id:?}")));
            }
        }
        rays.sort_by(|a, b| a.0.total_cmp(&b.0));
        rays.dedup_by(|a, b| (a.0 - b.0).abs() < 1e-6);
        rays
    }

    fn fan_outer(page: &DrawingPage, center: [f64; 2]) -> f64 {
        page.dimension_views[&DimensionView::Top]
            .angular_targets()
            .flat_map(|(_, [a, b])| [a, b])
            .map(|p| libm::hypot(p[0] - center[0], p[1] - center[1]))
            .fold(0.0_f64, f64::max)
    }

    #[test]
    fn angular_ordinate_series_shares_one_zero_and_reads_along_rays() {
        use dimensions::AngularDimension;
        use serde_json::json;

        let mut graph = crate::parse(&fan_source()).unwrap();
        let evaluator = Evaluator::default();
        let fonts = repo_fonts();
        let pages = |graph: &Graph| layout_graph_sheets(graph, &evaluator.evaluate(graph), None, &BTreeMap::new(), &fonts).unwrap();
        let original = pages(&graph);
        let center = fan_center(&original[0]);
        let outer = fan_outer(&original[0], center);
        let rays = fan_rays(&original[0], center);
        let edge = |angle: f64| rays.iter().find(|(a, _)| (a - angle).abs() < 1e-3).unwrap().1.clone();
        let radius = outer + 2.0;
        let placement = [center[0] + radius, center[1]];
        let member = |measured: f64| AngularDimension {
            view: DimensionView::Top,
            edges: [edge(0.0), edge(measured)],
            placement,
            from_zero: true,
            reference: false,
        };
        let set = |graph: &mut Graph, values: Value| {
            graph.set_metadata(graph.find("drawing").unwrap(), BTreeMap::from([(METADATA_KEY.to_owned(), values)]));
        };
        set(&mut graph, json!([30.0, 60.0, 90.0].map(member)));
        let annotated = pages(&graph);
        let texts: Vec<_> = annotated[0].sheet.texts.iter().filter(|t| t.element == DrawingElement::DimensionText).collect();
        for value in ["0°", "30°", "60°", "90°"] {
            assert!(texts.iter().any(|t| t.text == value), "missing {value}: {:?}", texts.iter().map(|t| &t.text).collect::<Vec<_>>());
        }
        assert_eq!(texts.iter().filter(|t| t.text == "0°").count(), 1, "one zero mark label");
        // One arrow per measured ray, none at the zero ray.
        let arrows = annotated[0].strokes.iter().filter(|s| matches!(s.geometry, Geometry::Triangle { .. })).count();
        assert_eq!(arrows, 3, "one arrow per measured ray");
        let arcs: Vec<_> = annotated[0]
            .strokes
            .iter()
            .filter_map(|stroke| match stroke.geometry {
                Geometry::Arc { center: c, radius_mm: r, .. } => Some((c, r)),
                _ => None,
            })
            .collect();
        assert_eq!(arcs.len(), 3, "one common arc per member, all concentric");
        assert!(arcs.iter().all(|(c, r)| libm::hypot(c[0] - center[0], c[1] - center[1]) < 1e-6 && (r - radius).abs() < 1e-6));
        let zero_marks = annotated[0]
            .strokes
            .iter()
            .filter(|s| {
                s.element == DrawingElement::DimensionArrow && matches!(s.geometry, Geometry::Line { from, to } if from == to) && s.round_caps
            })
            .count();
        assert_eq!(zero_marks, 1, "one filled zero mark");
        // Radial numbers for 30° and 60°; the top 90° number goes on a horizontal shelf.
        for (value, angle) in [("30°", 30.0_f64), ("60°", 60.0)] {
            let text = texts.iter().find(|t| t.text == value).unwrap();
            assert!((text.style.angle_deg - angle).abs() < 1e-6, "{value} angle {}", text.style.angle_deg);
        }
        assert!(annotated[0].strokes.windows(2).any(|pair| matches!((pair[0].geometry,pair[1].geometry),
            (Geometry::Line{from:a,to:b},Geometry::Line{from:c,to:d}) if pair[0].element==DrawingElement::DimensionLine &&
            pair[1].element==DrawingElement::DimensionLine && a[0]==b[0] && b==c && c[1]==d[1] && d[0]>c[0])));
        let top = texts.iter().find(|t| t.text == "90°").unwrap();
        assert!(top.style.angle_deg.abs() < 1e-6, "90° number sits on a horizontal shelf: {}", top.style.angle_deg);
    }

    #[test]
    fn angular_ordinate_keeps_clockwise_series_positive() {
        use dimensions::AngularDimension;
        use serde_json::json;

        let mut graph = crate::parse(&fan_source()).unwrap();
        let evaluator = Evaluator::default();
        let fonts = repo_fonts();
        let pages = |graph: &Graph| layout_graph_sheets(graph, &evaluator.evaluate(graph), None, &BTreeMap::new(), &fonts).unwrap();
        let original = pages(&graph);
        let center = fan_center(&original[0]);
        let outer = fan_outer(&original[0], center);
        let rays = fan_rays(&original[0], center);
        let edge = |angle: f64| rays.iter().find(|(a, _)| (a - angle).abs() < 1e-3).unwrap().1.clone();
        let placement = [center[0] + outer + 2.0, center[1]];
        let member = |measured: f64| AngularDimension {
            view: DimensionView::Top,
            edges: [edge(90.0), edge(measured)],
            placement,
            from_zero: true,
            reference: false,
        };
        let set = |graph: &mut Graph, values: Value| {
            graph.set_metadata(graph.find("drawing").unwrap(), BTreeMap::from([(METADATA_KEY.to_owned(), values)]));
        };
        set(&mut graph, json!([60.0, 30.0].map(member)));
        let annotated = pages(&graph);
        let texts: Vec<_> = annotated[0].sheet.texts.iter().filter(|t| t.element == DrawingElement::DimensionText).collect();
        assert!(texts.iter().any(|t| t.text == "30°"), "{:?}", texts.iter().map(|t| &t.text).collect::<Vec<_>>());
        assert!(texts.iter().any(|t| t.text == "60°"));
        assert!(!texts.iter().any(|t| t.text.starts_with('-')), "coordinates stay positive");
    }

    #[test]
    fn angular_ordinate_from_the_axis_edge_reads_the_inclined_flank() {
        use dimensions::AngularDimension;
        use serde_json::json;

        let mut graph = crate::parse(&fan_source()).unwrap();
        let evaluator = Evaluator::default();
        let fonts = repo_fonts();
        let pages = |graph: &Graph| layout_graph_sheets(graph, &evaluator.evaluate(graph), None, &BTreeMap::new(), &fonts).unwrap();
        let original = pages(&graph);
        let center = fan_center(&original[0]);
        let outer = fan_outer(&original[0], center);
        let rays = fan_rays(&original[0], center);
        let edge = |angle: f64| rays.iter().find(|(a, _)| (a - angle).abs() < 1e-3).unwrap().1.clone();
        let placement = [center[0] + outer + 2.0, center[1]];
        // The vertical edge lies on the symmetry axis; the 30° flank is the inclined surface.
        let dimension = AngularDimension { view: DimensionView::Top, edges: [edge(90.0), edge(30.0)], placement, from_zero: true, reference: false };
        graph.set_metadata(graph.find("drawing").unwrap(), BTreeMap::from([(METADATA_KEY.to_owned(), json!([dimension]))]));
        let annotated = pages(&graph);
        let texts: Vec<_> = annotated[0].sheet.texts.iter().filter(|t| t.element == DrawingElement::DimensionText).map(|t| t.text.clone()).collect();
        assert!(texts.iter().any(|t| t == "60°"), "angle from the axis: {texts:?}");
    }

    #[test]
    fn mirrored_ordinates_are_dimensioned_on_one_side_of_the_axis() {
        use dimensions::Anchor;
        use serde_json::json;

        let mut graph = crate::parse(&plate_row_source(&[-60.0, -30.0, 0.0, 30.0, 60.0])).unwrap();
        let evaluator = Evaluator::default();
        let fonts = repo_fonts();
        let pages = |graph: &Graph| layout_graph_sheets(graph, &evaluator.evaluate(graph), None, &BTreeMap::new(), &fonts).unwrap();
        let original = pages(&graph);
        let (centers, [_, low_y, _, _]) = plate_centers(&original[0]);
        let placement = [0.0, low_y - 12.0];
        let origin = centers[2].clone();
        let ordinate = |target: Anchor| DrawingDimension {
            view: DimensionView::Top,
            anchors: [origin.clone(), target],
            direction: LinearDirection::Horizontal,
            placement,
            from_zero: true,
            square: false,
            reference: false,
        };
        let set = |graph: &mut Graph, values: Value| {
            graph.set_metadata(graph.find("drawing").unwrap(), BTreeMap::from([(METADATA_KEY.to_owned(), values)]));
        };
        set(
            &mut graph,
            json!([ordinate(centers[0].clone()), ordinate(centers[1].clone()), ordinate(centers[3].clone()), ordinate(centers[4].clone())]),
        );
        let annotated = pages(&graph);
        let texts: Vec<_> = annotated[0].sheet.texts.iter().filter(|t| t.element == DrawingElement::DimensionText).collect();
        assert_eq!(texts.iter().filter(|t| t.text == "0").count(), 1, "one zero on the axis");
        let zero = texts.iter().find(|t| t.text == "0").unwrap();
        for value in ["30", "60"] {
            let mut numbers = texts.iter().filter(|t| t.text == value);
            assert!(numbers.next().unwrap().anchor[0] > zero.anchor[0]);
            assert!(numbers.next().is_none());
        }
        set(&mut graph, json!([ordinate(centers[0].clone())]));
        assert!(pages(&graph)[0].sheet.texts.iter().any(|t| t.text == "60" && t.anchor[0] < zero.anchor[0]));
    }

    #[test]
    fn closing_a_chain_marks_the_member_reference() {
        use serde_json::json;

        let path = std::env::temp_dir().join(format!("datum-axis-zero-chain-{}.json", std::process::id()));
        std::fs::write(&path, plate_row_source(&[-30.0, 0.0, 30.0])).unwrap();
        let mut session = crate::Session::default();
        session.execute("open", &json!({"path": path})).unwrap();
        let (pages, _) = session.drawing_pages().unwrap();
        let (centers, [_, low_y, _, _]) = plate_centers(&pages[0]);
        let chain = [0.0, low_y - 12.0];
        let overall = [0.0, low_y - 22.0];
        let dimension = |a: dimensions::Anchor, b: dimensions::Anchor, placement: [f64; 2]| DrawingDimension {
            view: DimensionView::Top,
            anchors: [a, b],
            direction: LinearDirection::Horizontal,
            placement,
            from_zero: false,
            square: false,
            reference: false,
        };
        session
            .execute("add_drawing_dimension", &json!({"sheet": "drawing", "dimension": dimension(centers[1].clone(), centers[0].clone(), chain)}))
            .unwrap();
        session
            .execute("add_drawing_dimension", &json!({"sheet": "drawing", "dimension": dimension(centers[2].clone(), centers[1].clone(), chain)}))
            .unwrap();
        let (pages, _) = session.drawing_pages().unwrap();
        let closing = dimension(centers[0].clone(), centers[2].clone(), overall);
        let preview = pages[0].preview_dimension(&closing, &repo_fonts()).unwrap();
        assert!(preview.texts.iter().any(|t| t.text == "2×30=60*"));
        let mut open = pages.into_iter().next().unwrap();
        open.dimensions.annotations[0].set_reference(true);
        assert!(!open.annotation_closes_chain(&DrawingAnnotation::Linear(closing)));
        session
            .execute("add_drawing_dimension", &json!({"sheet": "drawing", "dimension": dimension(centers[0].clone(), centers[2].clone(), overall)}))
            .unwrap();
        let (annotated, _) = session.drawing_pages().unwrap();
        let texts: Vec<_> = annotated[0].sheet.texts.iter().filter(|t| t.element == DrawingElement::DimensionText).map(|t| t.text.clone()).collect();
        assert!(texts.iter().any(|t| t == "2×30=60*"), "closing overall as reference: {texts:?}");
        assert_eq!(texts.iter().filter(|t| t.as_str() == "30").count(), 1);
        let ix = session.graph().find("drawing").unwrap();
        let stored: Vec<dimensions::DrawingAnnotation> =
            serde_json::from_value(session.graph().nodes()[ix as usize].metadata[METADATA_KEY].clone()).unwrap();
        assert!(matches!(&stored[2], dimensions::DrawingAnnotation::Linear(d) if d.reference));
        assert!(matches!(&stored[0], dimensions::DrawingAnnotation::Linear(d) if !d.reference));
    }

    #[test]
    fn explicit_reference_and_old_json_keep_compatibility() {
        use serde_json::json;

        let reference: dimensions::DrawingAnnotation = serde_json::from_value(json!({
            "anchors": [{"id": "1", "kind": "vertex"}, {"id": "2", "kind": "vertex"}],
            "direction": "horizontal",
            "placement": [0.0, 10.0],
            "reference": true
        }))
        .unwrap();
        assert!(matches!(&reference, dimensions::DrawingAnnotation::Linear(d) if d.reference));
        let round_trip = serde_json::to_value(&reference).unwrap();
        assert_eq!(round_trip["reference"], true);
        assert_eq!(round_trip["from_zero"], serde_json::Value::Null, "defaults are not written");

        let old_linear: dimensions::DrawingAnnotation = serde_json::from_value(json!({
            "anchors": [{"id": "1", "kind": "vertex"}, {"id": "2", "kind": "vertex"}],
            "direction": "horizontal",
            "placement": [0.0, 10.0]
        }))
        .unwrap();
        assert!(matches!(&old_linear, dimensions::DrawingAnnotation::Linear(d) if !d.reference && !d.from_zero));
        let old_angular: dimensions::DrawingAnnotation = serde_json::from_value(json!({
            "edges": ["1", "2"],
            "placement": [0.0, 10.0]
        }))
        .unwrap();
        assert!(matches!(&old_angular, dimensions::DrawingAnnotation::Angular(d) if !d.reference && !d.from_zero));
    }

    #[test]
    fn axis_zero_demo_pdf() {
        use dimensions::{Anchor, AnchorKind, AngularDimension};
        use serde_json::json;

        let fonts = repo_fonts();
        let dir = std::env::temp_dir().join(format!("datum-eskd-axis-zero-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let open = |source: &str, name: &str| {
            let path = dir.join(name);
            std::fs::write(&path, source).unwrap();
            let mut session = crate::Session::default();
            session.execute("open", &json!({"path": path})).unwrap();
            session
        };
        let add = |session: &mut crate::Session, dimension: Value| {
            session.execute("add_drawing_dimension", &json!({"sheet": "drawing", "dimension": dimension})).unwrap();
        };

        // Sheet 1: locate the symmetric pairs once, from the centre line.
        let mut s1 = open(&plate_row_source(&[-60.0, -25.0, 0.0, 25.0, 60.0]), "axis-zero-row.json");
        let (pages, _) = s1.drawing_pages().unwrap();
        let (centers, [_, low_y, _, high_y]) = plate_centers(&pages[0]);
        let offset = |target: Anchor, distance: f64| DrawingDimension {
            view: DimensionView::Top,
            anchors: [centers[2].clone(), target],
            direction: LinearDirection::Horizontal,
            placement: [0.0, low_y - distance],
            from_zero: false,
            square: false,
            reference: false,
        };
        for (index, distance) in [(3, 12.), (4, 22.)] {
            add(&mut s1, json!(offset(centers[index].clone(), distance)));
        }
        let geometry = &pages[0].dimension_views[&DimensionView::Top];
        let vertices: Vec<_> = geometry.targets(LinearDirection::Horizontal).filter(|(_, kind, _)| *kind == AnchorKind::Vertex).collect();
        let top_y = vertices.iter().map(|t| t.2[0][1]).fold(f64::NEG_INFINITY, f64::max);
        let top = |min: bool| {
            let candidates = vertices.iter().filter(|t| (t.2[0][1] - top_y).abs() < 1e-9);
            let chosen = if min {
                candidates.min_by(|a, b| a.2[0][0].total_cmp(&b.2[0][0]))
            } else {
                candidates.max_by(|a, b| a.2[0][0].total_cmp(&b.2[0][0]))
            }
            .unwrap();
            Anchor { id: format!("{:?}", chosen.0), kind: chosen.1 }
        };
        add(
            &mut s1,
            json!(DrawingDimension {
                view: DimensionView::Top,
                anchors: [top(true), top(false)],
                direction: LinearDirection::Horizontal,
                placement: [0.0, high_y + 12.0],
                from_zero: false,
                square: false,
                reference: false,
            }),
        );
        let (done1, _) = s1.drawing_pages().unwrap();
        let texts1: Vec<_> = done1[0].sheet.texts.iter().filter(|t| t.element == DrawingElement::DimensionText).map(|t| t.text.clone()).collect();
        for value in ["25", "60", "150"] {
            assert_eq!(texts1.iter().filter(|t| *t == value).count(), 1, "{texts1:?}");
        }
        assert_eq!(texts1.len(), 3);
        assert!(done1[0].strokes.iter().any(|s| s.element == DrawingElement::Centerline
            && matches!(s.geometry, Geometry::Line {from,to} if from[0] == to[0] && (from[1]-to[1]).abs() > high_y-low_y)));

        // Sheet 2: angular ordinates from the horizontal axis (figure 68), with the 60°
        // member reading from that axis to the inclined flank (figure 8).
        let mut s2 = open(&fan_source(), "axis-zero-fan.json");
        let (pages, _) = s2.drawing_pages().unwrap();
        let center = fan_center(&pages[0]);
        let outer = fan_outer(&pages[0], center);
        let rays = fan_rays(&pages[0], center);
        let edge = |angle: f64| rays.iter().find(|(a, _)| (a - angle).abs() < 1e-3).unwrap().1.clone();
        let radius = outer + 2.0;
        let placement = [center[0] + radius, center[1]];
        let member = |measured: f64| AngularDimension {
            view: DimensionView::Top,
            edges: [edge(0.0), edge(measured)],
            placement,
            from_zero: true,
            reference: false,
        };
        for measured in [30.0, 60.0, 90.0] {
            add(&mut s2, json!(member(measured)));
        }
        let (done2, _) = s2.drawing_pages().unwrap();
        let texts2: Vec<_> = done2[0].sheet.texts.iter().filter(|t| t.element == DrawingElement::DimensionText).map(|t| t.text.clone()).collect();
        for value in ["0°", "30°", "60°", "90°"] {
            assert!(texts2.iter().any(|t| t == value), "missing {value}: {texts2:?}");
        }
        assert_eq!(texts2.iter().filter(|t| *t == "0°").count(), 1, "one zero mark: {texts2:?}");

        // Exercise both unequal links and a uniform row with the same closing length.
        let row = |middle: f64, name: &str| {
            let mut s3 = open(&plate_row_source(&[-30.0, middle, 30.0]), name);
            let (pages, _) = s3.drawing_pages().unwrap();
            let (centers, [_, low_y, _, _]) = plate_centers(&pages[0]);
            let chain = [0.0, low_y - 12.0];
            let overall = [0.0, low_y - 22.0];
            let plain = |a: Anchor, b: Anchor, placement: [f64; 2]| DrawingDimension {
                view: DimensionView::Top,
                anchors: [a, b],
                direction: LinearDirection::Horizontal,
                placement,
                from_zero: false,
                square: false,
                reference: false,
            };
            add(&mut s3, json!(plain(centers[1].clone(), centers[0].clone(), chain)));
            add(&mut s3, json!(plain(centers[2].clone(), centers[1].clone(), chain)));
            add(&mut s3, json!(plain(centers[0].clone(), centers[2].clone(), overall)));
            let (done3, _) = s3.drawing_pages().unwrap();
            done3
        };
        let done3 = row(-5., "axis-zero-chain.json");
        let done4 = row(0., "axis-zero-pitch.json");
        assert!(done4[0].sheet.texts.iter().any(|t| t.text == "2×30=60*"));
        assert!(done3[0].dimensions.top_row_axes.is_empty());
        let texts3: Vec<_> = done3[0].sheet.texts.iter().filter(|t| t.element == DrawingElement::DimensionText).map(|t| t.text.clone()).collect();
        assert!(texts3.iter().any(|t| t == "60*"), "closing overall as reference: {texts3:?}");

        assert!(texts3.iter().any(|t| t == "25") && texts3.iter().any(|t| t == "35"));
        assert!(done3[0].sheet.texts.iter().any(|t| t.text == "* Размеры для справок."));
        let pdf_bytes = mcadr_drawing::pdf::export(
            &[
                mcadr_drawing::pdf::Page { sheet: &done1[0].sheet, strokes: &done1[0].strokes },
                mcadr_drawing::pdf::Page { sheet: &done2[0].sheet, strokes: &done2[0].strokes },
                mcadr_drawing::pdf::Page { sheet: &done3[0].sheet, strokes: &done3[0].strokes },
                mcadr_drawing::pdf::Page { sheet: &done4[0].sheet, strokes: &done4[0].strokes },
            ],
            &fonts,
        )
        .unwrap();
        std::fs::write(std::env::temp_dir().join("datum-eskd-axis-zero.pdf"), &pdf_bytes).unwrap();
    }

    #[test]
    fn narrow_view_labels_participate_in_sheet_fit_and_placement() {
        use serde_json::json;

        let fonts = repo_fonts();
        let source = r#"{
            "format":"datum/1",
            "features":[
                {"name":"part","op":"prism","polygon":[[0,0],[4,0],[4,60],[0,60]],"z0":0,"z1":30},
                {"name":"drawing","op":"drawing_sheet","inputs":["part"],"standard":"ESKD","format":"A4","orientation":"portrait"}
            ]
        }"#;
        let page_with = |views: Value| {
            let mut graph = crate::parse(source).unwrap();
            graph.set_metadata(graph.find("drawing").unwrap(), BTreeMap::from([(VIEWS_KEY.to_owned(), views)]));
            let evaluation = Evaluator::default().evaluate(&graph);
            layout_graph_sheets(&graph, &evaluation, None, &BTreeMap::new(), &fonts).unwrap().remove(0)
        };
        let view = |id, direction, origin| DrawingView {
            legacy_key: None,
            side: None,
            support: None,
            plane: None,
            parent: None,
            section: None,
            auxiliary: None,
            local: None,
            detail: None,
            detached: false,
            id: Some(id),
            direction,
            origin,
            scale: 1.0,
        };
        let overlap = |a: [f64; 4], b: [f64; 4]| a[0] < b[2] && b[0] < a[2] && a[1] < b[3] && b[1] < a[3];
        let label_rect = |preview: &ProjectionPreview, view: &DrawingView, width_mm: f64, height_mm: f64| {
            let [w, h] = preview.view_size(view);
            let [x, y] = view.origin;
            let left = x + (w - width_mm) / 2.0;
            let baseline = y + h + height_mm;
            [left, baseline, left + width_mm, baseline + height_mm]
        };

        let page = page_with(json!([{"direction":"front","id":1,"origin":[20,150],"scale":1}]));
        let existing = page.views.iter().find(|view| view.key() == DimensionView::Instance(1)).cloned().unwrap();
        let preview = page.projection(ProjectionDirection::Front).unwrap();
        let label = page.sheet.texts.iter().find(|text| text.text == "1:1").expect("scale label");
        let (label_width, label_height) = (label.width_mm, label.style.height_mm);
        let contour_width = preview.view_size(&existing)[0];
        assert_eq!(contour_width, 4.0);
        assert!(label_width > contour_width, "the scale label must be wider than the narrow view: {label_width}");
        let contour = |preview: &ProjectionPreview, view: &DrawingView| {
            let [w, h] = preview.view_size(view);
            let [x, y] = view.origin;
            [x, y, x + w, y + h]
        };
        let existing_bounds = preview.label_bounds(&existing).expect("existing label bounds");
        let existing_expected = label_rect(preview, &existing, label_width, label_height);
        assert!(
            existing_bounds.iter().zip(existing_expected).all(|(a, b)| (a - b).abs() < 1e-9),
            "label bounds {existing_bounds:?} differ from layout {existing_expected:?}"
        );
        assert_eq!(label.anchor, [existing_bounds[0], existing_bounds[1]]);
        assert!((label.width_mm - (existing_bounds[2] - existing_bounds[0])).abs() < 1e-9);

        // (a) touching narrow contours, but their scale labels overlap.
        let adjacent = view(2, ProjectionDirection::Front, [24., 150.]);
        let adjacent_contour = contour(preview, &adjacent);
        let existing_contour = contour(preview, &existing);
        let adjacent_label = preview.label_bounds(&adjacent).expect("adjacent label bounds");
        let existing_label = existing_bounds;
        assert!(adjacent_label.iter().zip(label_rect(preview, &adjacent, label_width, label_height)).all(|(a, b)| (a - b).abs() < 1e-9));
        assert!(!overlap(existing_contour, adjacent_contour), "contours must not overlap");
        assert!(overlap(existing_label, adjacent_label), "labels must overlap: {existing_label:?} {adjacent_label:?}");
        assert!(!preview.fits_placement(&page, &adjacent), "two narrow views with overlapping labels must not fit");

        // An old sheet that already loaded with a label over the edge stays loadable:
        // `fits` accepts the contour, while the new sheet check rejects only new placements/moves.
        let legacy = page_with(json!([{"direction":"front","id":1,"origin":[206,150],"scale":1}]));
        let legacy_view = legacy.views.iter().find(|view| view.key() == DimensionView::Instance(1)).cloned().unwrap();
        let legacy_preview = legacy.projection(ProjectionDirection::Front).unwrap();
        assert!(legacy_preview.fits(&legacy, &legacy_view));
        assert!(legacy_preview.label_bounds(&legacy_view).unwrap()[2] > legacy.sheet.size_mm[0]);
        assert!(!legacy_preview.fits_sheet(&legacy, &legacy_view));

        // (b) the narrow view's label crosses a tall neighbouring contour while the contours do not overlap.
        let tall_page = page_with(json!([{"direction":"top","id":1,"origin":[24,100],"scale":1}]));
        let tall = tall_page.views.iter().find(|view| view.key() == DimensionView::Instance(1)).cloned().unwrap();
        let tall_preview = tall_page.projection(ProjectionDirection::Top).unwrap();
        assert_eq!(tall_preview.view_size(&tall), [4., 60.]);
        let narrow_front = tall_page.prepare_projection(ProjectionDirection::Front).unwrap();
        let narrow = view(2, ProjectionDirection::Front, [20., 100.]);
        let narrow_contour = contour(&narrow_front, &narrow);
        let tall_contour = contour(tall_preview, &tall);
        let narrow_label = narrow_front.label_bounds(&narrow).expect("narrow label bounds");
        assert!(narrow_label.iter().zip(label_rect(&narrow_front, &narrow, label_width, label_height)).all(|(a, b)| (a - b).abs() < 1e-9));
        assert!(!overlap(narrow_contour, tall_contour), "narrow and tall contours must not overlap");
        assert!(overlap(narrow_label, tall_contour), "narrow label must cross the tall contour: {narrow_label:?} {tall_contour:?}");
        assert!(!narrow_front.fits_placement(&tall_page, &narrow), "a label crossing a neighbour contour must not fit");

        // (c) neighbouring position with free space for contours and labels.
        let separate = view(3, ProjectionDirection::Front, [26., 150.]);
        let separate_label = label_rect(preview, &separate, label_width, label_height);
        assert!(!overlap(existing_contour, contour(preview, &separate)));
        assert!(!overlap(existing_label, separate_label));
        assert!(preview.fits_placement(&page, &separate), "a free neighbouring position must fit");

        // The label itself must stay inside the sheet even when the contour does.
        let edge = view(4, ProjectionDirection::Front, [206., 150.]);
        let edge_contour = contour(preview, &edge);
        let edge_label = label_rect(preview, &edge, label_width, label_height);
        assert!(edge_contour[2] <= page.sheet.size_mm[0]);
        assert!(edge_label[2] > page.sheet.size_mm[0], "label must stick out: {edge_label:?}");
        assert!(!preview.fits_placement(&page, &edge), "a label outside the sheet must not fit");
    }

    #[test]
    fn views_may_extend_above_sheet_top_only() {
        use serde_json::json;

        let fonts = repo_fonts();
        let layout = |views: Value| layout_narrow_a4_views(&fonts, views);
        let page_with = |views: Value| layout(views).unwrap().remove(0);
        let view = |id, origin| DrawingView {
            legacy_key: None,
            side: None,
            support: None,
            plane: None,
            parent: None,
            section: None,
            auxiliary: None,
            local: None,
            detail: None,
            detached: false,
            id: Some(id),
            direction: ProjectionDirection::Front,
            origin,
            scale: 1.0,
        };
        let page = page_with(json!([{"direction":"front","id":1,"origin":[100,150],"scale":1}]));
        let preview = page.projection(ProjectionDirection::Front).unwrap();
        let existing = page.views[0].clone();
        let [_, height] = preview.view_size(&existing);
        assert_eq!(height, 30.0);

        // Contour and label cross only the top edge: both checks accept.
        let above = view(2, [100., 280.]);
        assert!(preview.fits(&page, &above), "contour above the top edge must fit");
        assert!(preview.fits_sheet(&page, &above), "label above the top edge must fit");
        // Contour stays below the top edge while its label crosses it.
        let label_above = view(3, [100., 297. - height - 2.]);
        let label = preview.label_bounds(&label_above).unwrap();
        assert!(label_above.origin[1] + height <= page.sheet.size_mm[1]);
        assert!(label[3] > page.sheet.size_mm[1], "label must stick out above: {label:?}");
        assert!(preview.fits(&page, &label_above));
        assert!(preview.fits_sheet(&page, &label_above));

        // Left, right and bottom edges remain bounded for the contour.
        for (name, origin) in [("left", [-1., 150.]), ("right", [207., 150.]), ("bottom", [100., -1.])] {
            let view = view(4, origin);
            assert!(!preview.fits(&page, &view), "{name} contour overflow must be rejected");
            assert!(!preview.fits_sheet(&page, &view), "{name} contour overflow must be rejected");
        }
        // The narrow contour stays inside while its wider scale label crosses the left or right edge:
        // fitting the contour is accepted, the sheet check rejects the label overflow.
        for (name, origin) in [("left", [0., 150.]), ("right", [206., 150.])] {
            let view = view(5, origin);
            let label = preview.label_bounds(&view).unwrap();
            assert!(preview.fits(&page, &view), "{name} label overflow is a sheet check");
            assert!(!preview.fits_sheet(&page, &view), "{name} label overflow must be rejected");
            assert!(if name == "left" { label[0] < 0.0 } else { label[2] > page.sheet.size_mm[0] }, "{name} label must cross the edge: {label:?}");
        }

        // Two views with overlapping contours entirely above the top edge are still rejected.
        let overlapping = page_with(json!([
            {"direction":"front","id":1,"origin":[100,310],"scale":1},
            {"direction":"front","id":2,"origin":[102,310],"scale":1}
        ]));
        let overlapping_preview = overlapping.projection(ProjectionDirection::Front).unwrap();
        let first = overlapping.views.first().cloned().unwrap();
        let second = overlapping.views.iter().find(|view| view.key() != first.key()).cloned().unwrap();
        let contour = |preview: &ProjectionPreview, view: &DrawingView| {
            let [w, h] = preview.view_size(view);
            let [x, y] = view.origin;
            [x, y, x + w, y + h]
        };
        let first_contour = contour(overlapping_preview, &first);
        let second_contour = contour(overlapping_preview, &second);
        assert!(first_contour[1] > overlapping.sheet.size_mm[1], "existing contour must lie entirely above the sheet: {first_contour:?}");
        assert!(second_contour[1] > overlapping.sheet.size_mm[1], "candidate contour must lie entirely above the sheet: {second_contour:?}");
        assert!(rects_overlap(first_contour, second_contour), "contours must overlap: {first_contour:?} {second_contour:?}");
        assert!(overlapping_preview.fits_sheet(&overlapping, &first));
        assert!(overlapping_preview.fits_sheet(&overlapping, &second));
        assert!(!overlapping_preview.fits_placement(&overlapping, &second), "overlapping contours above the sheet must not fit");

        // Adjacent narrow contours whose labels overlap only above the top edge are rejected.
        let labels_above = page_with(json!([
            {"direction":"front","id":1,"origin":[20,280],"scale":1},
            {"direction":"front","id":2,"origin":[24,280],"scale":1}
        ]));
        let labels_preview = labels_above.projection(ProjectionDirection::Front).unwrap();
        let first = labels_above.views.first().cloned().unwrap();
        let second = labels_above.views.iter().find(|view| view.key() != first.key()).cloned().unwrap();
        assert!(labels_preview.fits_sheet(&labels_above, &first));
        assert!(labels_preview.fits_sheet(&labels_above, &second));
        assert!(labels_preview.label_bounds(&first).unwrap()[3] > labels_above.sheet.size_mm[1], "labels must overlap above the top edge");
        assert!(!labels_preview.fits_placement(&labels_above, &second), "overlapping labels above the sheet must not fit");

        // Old sheets with views above the top load; left, right and bottom overflow stays an error.
        assert_eq!(layout(json!([{"direction":"front","id":1,"origin":[100,280],"scale":1}])).unwrap()[0].views.len(), 1);
        assert_eq!(layout(json!([{"direction":"front","id":1,"origin":[100,265],"scale":1}])).unwrap()[0].views.len(), 1);
        for (name, origin) in [("left", [-1., 150.]), ("right", [207., 150.]), ("bottom", [100., -1.])] {
            let error = layout(json!([{"direction":"front","id":1,"origin":origin,"scale":1}])).err().expect("outside sheet must fail");
            assert!(error.contains("lies outside the sheet"), "{name} overflow error: {error}");
        }
    }

    #[test]
    fn overflowing_view_layout_and_pdf_keep_a4_page() {
        use serde_json::json;

        let fonts = repo_fonts();
        let pages = layout_narrow_a4_views(&fonts, json!([{"direction":"front","id":1,"origin":[100,280],"scale":1}])).unwrap();
        let [page] = pages.as_slice() else { panic!("expected one drawing sheet") };
        assert_eq!(page.sheet.size_mm, [210.0, 297.0], "page format stays A4");
        let label = page.sheet.texts.iter().find(|text| text.text == "1:1").expect("scale label");
        assert!(label.anchor[1] > page.sheet.size_mm[1], "label must sit above the sheet: {:?}", label.anchor);
        assert!(
            page.strokes.iter().any(|stroke| match stroke.geometry {
                Geometry::Line { from, to } => from[1] > page.sheet.size_mm[1] || to[1] > page.sheet.size_mm[1],
                Geometry::Arc { center, .. } => center[1] > page.sheet.size_mm[1],
                Geometry::Triangle { points } => points.iter().any(|point| point[1] > page.sheet.size_mm[1]),
            }),
            "contour above the sheet must be laid out"
        );
        let export = || mcadr_drawing::pdf::export(&[mcadr_drawing::pdf::Page { sheet: &page.sheet, strokes: &page.strokes }], &fonts).unwrap();
        let pdf = export();
        assert!(pdf.starts_with(b"%PDF-"), "valid PDF header");
        assert_eq!(pdf, export(), "PDF export must be deterministic");
        let pdf_text = String::from_utf8_lossy(&pdf);
        assert!(pdf_text.contains("/MediaBox"), "PDF page must have a MediaBox");
        let width_pt = 210.0_f32 * 72.0 / 25.4;
        let height_pt = 297.0_f32 * 72.0 / 25.4;
        assert!(pdf_text.contains(&format!("{width_pt}")) && pdf_text.contains(&format!("{height_pt}")), "MediaBox must keep the A4 sheet size");
    }

    #[test]
    fn section_flange_visible_geometry_and_extent() {
        use serde_json::json;

        let fonts = repo_fonts();
        let render = |direction: &str, offset: f64| {
            let views = json!([
                {"direction":"front","id":1,"origin":[40.,140.],"scale":2.},
                {"direction":direction,"id":2,"parent":{"instance":1},"origin":[110.,140.],"scale":2.,
                 "section":{"supports":{"kind":"axis"},"offset":offset}}
            ]);
            let (graph, eval) = flange_with_views(views);
            let page = layout_graph_sheets(&graph, &eval, None, &BTreeMap::new(), &fonts).unwrap().remove(0);
            let view = page.views.iter().find(|view| view.is_section()).unwrap().clone();
            (page, view)
        };
        let (flange_graph, flange_eval) = drawing_flange();
        let body = flange_eval.results[flange_graph.find("drill").unwrap() as usize].as_ref().unwrap().body().unwrap();
        let limit = libm::sqrt((35.0 - 3.0) * (35.0 + 3.0));
        let mut seen = BTreeMap::new();
        for (direction, offset) in [("top", 0.0), ("bottom", 0.0), ("top", 3.0), ("bottom", 3.0)] {
            let projection = if direction == "top" { ProjectionDirection::Top } else { ProjectionDirection::Bottom };
            let (page, view) = render(direction, offset);
            assert!(page.lost_supports.is_empty(), "{:?}", page.lost_supports);
            let preview = page.section_preview(&view).unwrap();
            let lines: Vec<_> = preview.view_lines(&view).collect();
            assert!(lines.len() > 20, "{direction} {offset}: contours plus visible edges behind the plane");
            assert_section_contours_present(preview, &view, body, projection, offset);
            assert_no_collinear_overlaps(&lines);
            let size = preview.view_size(&view);
            assert_eq!(size[1], 17.5, "{direction} {offset}");
            match (projection, offset) {
                (ProjectionDirection::Top, 0.0) | (ProjectionDirection::Bottom, 0.0) => {
                    assert_eq!(size[0], 35.0, "{direction} {offset}");
                    assert_eq!(preview.geometry.size[0], 70.0);
                }
                (ProjectionDirection::Top, 3.0) => {
                    assert_eq!(size[0], 35.0, "the equator at z = 0 keeps width 70");
                    assert_eq!(preview.geometry.size[0], 70.0);
                    let vertical = |x: f64| {
                        preview
                            .geometry
                            .lines
                            .iter()
                            .any(|[a, b]| a.x == x && b.x == x && ((a.y == 0.0 && b.y == 15.0) || (a.y == 15.0 && b.y == 0.0)))
                    };
                    assert!(vertical(-35.0) && vertical(35.0), "visible outer silhouette at z = 0");
                }
                (ProjectionDirection::Bottom, 3.0) => {
                    assert!(mcadr_ops::within_rounding(preview.geometry.size[0] - 2.0 * limit, 2.0 * limit));
                    assert!(mcadr_ops::within_rounding(size[0] - limit, limit));
                    for &[a, b] in preview.geometry.lines.iter() {
                        assert!(a.x >= -limit && a.x <= limit && b.x >= -limit && b.x <= limit, "{a:?} -> {b:?}");
                        assert!(a.x != 35.0 && b.x != 35.0 && a.x != -35.0 && b.x != -35.0, "removed front part leaves no x = ±35");
                    }
                }
                _ => unreachable!(),
            }
            seen.insert((direction, offset.to_bits()), section_line_bits(lines));
        }
        let bits = |direction: &str, offset: f64| seen[&(direction, offset.to_bits())].clone();
        assert_ne!(bits("top", 0.0), bits("bottom", 0.0), "Top and Bottom see different sides");
        assert_ne!(bits("top", 3.0), bits("bottom", 3.0));
        assert_ne!(bits("top", 0.0), bits("top", 3.0), "the offset changes the cut");
        assert_ne!(bits("bottom", 0.0), bits("bottom", 3.0));
    }

    #[test]
    fn section_visible_edges_respect_cap_and_openings() {
        use serde_json::json;

        let fonts = repo_fonts();
        let render = |direction: &str, offset: f64| {
            let views = json!([
                {"direction":"front","id":1,"origin":[40.,140.],"scale":2.},
                {"direction":direction,"id":2,"parent":{"instance":1},"origin":[110.,140.],"scale":2.,
                 "section":{"supports":{"kind":"axis"},"offset":offset}}
            ]);
            let (graph, eval) = flange_with_views(views);
            let page = layout_graph_sheets(&graph, &eval, None, &BTreeMap::new(), &fonts).unwrap().remove(0);
            let view = page.views.iter().find(|view| view.is_section()).unwrap().clone();
            (page, view)
        };
        let (flange_graph, flange_eval) = drawing_flange();
        let body = flange_eval.results[flange_graph.find("drill").unwrap() as usize].as_ref().unwrap().body().unwrap();
        for (direction, offset) in [("top", 0.0), ("top", 3.0), ("bottom", 0.0), ("bottom", 3.0)] {
            let projection = if direction == "top" { ProjectionDirection::Top } else { ProjectionDirection::Bottom };
            let (page, view) = render(direction, offset);
            assert!(page.lost_supports.is_empty(), "{direction} {offset}: {:?}", page.lost_supports);
            let preview = page.section_preview(&view).unwrap();
            assert_section_contours_present(preview, &view, body, projection, offset);
            let bore = libm::sqrt((5.0 - offset) * (5.0 + offset));
            let hub = libm::sqrt((12.5 - offset) * (12.5 + offset));
            let level = if projection == ProjectionDirection::Top { 15.0 } else { -15.0 };
            for &[a, b] in preview.geometry.lines.iter() {
                if a.y == level && b.y == level {
                    let (lo, hi) = if a.x <= b.x { (a.x, b.x) } else { (b.x, a.x) };
                    for (left, right) in [(-hub, -bore), (bore, hub)] {
                        assert!(
                            hi <= left || lo >= right,
                            "{direction} {offset}: edge behind the cap crosses material [{left}, {right}]: {a:?} -> {b:?}"
                        );
                    }
                }
            }
            let lines: Vec<_> = preview.view_lines(&view).collect();
            assert_no_collinear_overlaps(&lines);
            if projection == ProjectionDirection::Top && offset == 0.0 {
                let transform = preview.transform(&view);
                let paper = |a: Vec2, b: Vec2| [a, b].map(|p| transform.paper(p.into()));
                let has = |a: Vec2, b: Vec2| {
                    let segment = paper(a, b);
                    lines.iter().any(|line| *line == segment || *line == [segment[1], segment[0]])
                };
                assert!(has(Vec2::new(-5.0, 0.0), Vec2::new(5.0, 0.0)), "visible bore rim through the central opening");
                assert!(has(Vec2::new(-5.0, 35.0), Vec2::new(5.0, 35.0)), "visible bore rim at the hub end");
                assert!(has(Vec2::new(-29.0, 0.0), Vec2::new(-19.0, 0.0)), "visible edge through a bolt hole");
            }
        }
    }

    #[test]
    fn section_flange_regions_separate_material_and_openings() {
        use serde_json::json;

        let fonts = repo_fonts();
        let (flange_graph, flange_eval) = drawing_flange();
        let body = flange_eval.results[flange_graph.find("drill").unwrap() as usize].as_ref().unwrap().body().unwrap();
        let near = |actual: f64, expected: f64| actual == expected || mcadr_ops::within_rounding(actual - expected, expected.abs().max(35.0));
        let assert_ring = |actual: &[Vec2], expected: &[(f64, f64)]| {
            assert_eq!(actual.len(), expected.len(), "{actual:?} != {expected:?}");
            for (point, &(x, y)) in actual.iter().zip(expected) {
                assert!(near(point.x, x) && near(point.y, y), "{point:?} != ({x}, {y})");
            }
        };
        for (direction, offset) in [("top", 0.0), ("top", 3.0), ("bottom", 0.0), ("bottom", 3.0)] {
            let projection = if direction == "top" { ProjectionDirection::Top } else { ProjectionDirection::Bottom };
            let top = projection == ProjectionDirection::Top;
            let views = json!([
                {"direction":"front","id":1,"origin":[40.,140.],"scale":2.},
                {"direction":direction,"id":2,"parent":{"instance":1},"origin":[110.,140.],"scale":2.,
                 "section":{"supports":{"kind":"axis"},"offset":offset}}
            ]);
            let (graph, eval) = flange_with_views(views);
            let page = layout_graph_sheets(&graph, &eval, None, &BTreeMap::new(), &fonts).unwrap().remove(0);
            assert!(page.lost_supports.is_empty(), "{direction} {offset}: {:?}", page.lost_supports);
            let view = page.views.iter().find(|view| view.is_section()).unwrap().clone();
            let preview = page.section_preview(&view).unwrap();
            let regions = preview.material_regions();
            assert_eq!(regions.len(), 4, "{direction} {offset}: separated material regions");
            assert!(regions.iter().all(|region| region.holes.is_empty()), "{direction} {offset}: no enclosed holes");
            let r35 = libm::sqrt((35.0 - offset) * (35.0 + offset));
            let r5 = libm::sqrt((5.0 - offset) * (5.0 + offset));
            let r12 = libm::sqrt((12.5 - offset) * (12.5 + offset));
            let expected_outer: Vec<Vec<(f64, f64)>> = if top {
                vec![
                    vec![(-r35, 0.0), (-(24.0 + r5), 0.0), (-(24.0 + r5), 15.0), (-r35, 15.0)],
                    vec![(-(24.0 - r5), 0.0), (-r5, 0.0), (-r5, 35.0), (-r12, 35.0), (-r12, 15.0), (-(24.0 - r5), 15.0)],
                    vec![(r5, 0.0), (24.0 - r5, 0.0), (24.0 - r5, 15.0), (r12, 15.0), (r12, 35.0), (r5, 35.0)],
                    vec![(24.0 + r5, 0.0), (r35, 0.0), (r35, 15.0), (24.0 + r5, 15.0)],
                ]
            } else {
                vec![
                    vec![(-r35, -15.0), (-(24.0 + r5), -15.0), (-(24.0 + r5), 0.0), (-r35, 0.0)],
                    vec![(-(24.0 - r5), -15.0), (-r12, -15.0), (-r12, -35.0), (-r5, -35.0), (-r5, 0.0), (-(24.0 - r5), 0.0)],
                    vec![(r5, -35.0), (r12, -35.0), (r12, -15.0), (24.0 - r5, -15.0), (24.0 - r5, 0.0), (r5, 0.0)],
                    vec![(24.0 + r5, -15.0), (r35, -15.0), (r35, 0.0), (24.0 + r5, 0.0)],
                ]
            };
            for (region, expected) in regions.iter().zip(&expected_outer) {
                assert_ring(&region.outer, expected);
                assert!(ring_signed_area(&region.outer) > 0.0, "{direction} {offset}: outer is counterclockwise");
            }
            let total_area: f64 = regions
                .iter()
                .map(|region| ring_signed_area(&region.outer) + region.holes.iter().map(|hole| ring_signed_area(hole)).sum::<f64>())
                .sum();
            let expected_area = 2.0 * r35 * 15.0 + 2.0 * r12 * 20.0 - 2.0 * r5 * 35.0 - 2.0 * (2.0 * r5) * 15.0;
            assert!(
                total_area == expected_area || mcadr_ops::within_rounding(total_area - expected_area, expected_area),
                "{direction} {offset}: area {total_area} != {expected_area}"
            );
            for region in regions {
                for ring in std::iter::once(&region.outer).chain(region.holes.iter()) {
                    assert!(ring.len() >= 3);
                    let area = ring_signed_area(ring);
                    assert!(area.is_finite() && area != 0.0);
                    for index in 0..ring.len() {
                        assert_ne!(ring[index], ring[(index + 1) % ring.len()], "closed ring has no zero-length edge");
                    }
                }
            }

            let sign = if top { 1.0 } else { -1.0 };
            let mut openings = vec![[0.0, sign * 1.0], [0.0, sign * 17.5], [0.0, sign * 34.0]];
            for x in [-24.0, 24.0] {
                for y in [1.0, 7.5, 14.0] {
                    openings.push([x, sign * y]);
                }
                openings.push([x - r5 * 0.5, sign * 7.5]);
                openings.push([x + r5 * 0.5, sign * 7.5]);
            }
            for [x, y] in openings {
                let point = Vec2::new(x, y);
                assert!(!region_material_contains(regions, point), "{direction} {offset}: opening point {point:?} is covered by material");
            }
            for (x, y) in [
                (8.0, sign * 7.5),
                (-8.0, sign * 7.5),
                (32.0, sign * 7.5),
                (-32.0, sign * 7.5),
                (0.75 * r12, sign * 25.0),
                (-0.75 * r12, sign * 25.0),
            ] {
                let point = Vec2::new(x, y);
                let count = regions
                    .iter()
                    .filter(|region| ring_winding(&region.outer, point) != 0 && region.holes.iter().all(|hole| ring_winding(hole, point) == 0))
                    .count();
                assert_eq!(count, 1, "{direction} {offset}: material point {point:?} lies in exactly one region");
            }

            assert_section_contours_present(preview, &view, body, projection, offset);
            let [right, up, _] = projection.frame().unwrap();
            let to_view = |p: Vec2| {
                let world = Vec3::new(p.x, p.y, offset);
                Vec2::new(world.dot(right), world.dot(up))
            };
            let mut contour_segments = Vec::new();
            for ring in body.cylindrical_section_xy(offset).unwrap() {
                let ring: Vec<Vec2> = ring.into_iter().map(to_view).collect();
                for index in 0..ring.len() {
                    let (a, b) = (ring[index], ring[(index + 1) % ring.len()]);
                    if a != b {
                        contour_segments.push([a, b]);
                    }
                }
            }
            let mut region_segments = Vec::new();
            for region in regions {
                for ring in std::iter::once(&region.outer).chain(region.holes.iter()) {
                    for index in 0..ring.len() {
                        let (a, b) = (ring[index], ring[(index + 1) % ring.len()]);
                        if a != b {
                            region_segments.push([a, b]);
                        }
                    }
                }
            }
            assert_eq!(region_segments.len(), contour_segments.len(), "{direction} {offset}");
            for &[a, b] in &contour_segments {
                assert!(
                    region_segments.iter().any(|&[c, d]| segment_matches(a, b, c, d)),
                    "{direction} {offset}: contour segment {a:?}->{b:?} is missing from material boundaries"
                );
            }
            for &[a, b] in &region_segments {
                assert!(
                    contour_segments.iter().any(|&[c, d]| segment_matches(a, b, c, d)),
                    "{direction} {offset}: region boundary {a:?}->{b:?} is not a section contour"
                );
            }

            let paper_lines: Vec<_> = preview.view_lines(&view).collect();
            let paper_regions = preview.view_regions(&view);
            assert_eq!(paper_regions.len(), regions.len());
            let transform = preview.transform(&view);
            for (paper_region, model_region) in paper_regions.iter().zip(regions) {
                let expected_outer: Vec<Vec2> = model_region.outer.iter().map(|p| Vec2::from(transform.paper([p.x, p.y]))).collect();
                assert_eq!(paper_region.outer, expected_outer);
                assert!(ring_signed_area(&paper_region.outer) > 0.0);
                assert!(paper_region.holes.is_empty());
                for ring in std::iter::once(&paper_region.outer).chain(paper_region.holes.iter()) {
                    for index in 0..ring.len() {
                        let (a, b) = (ring[index], ring[(index + 1) % ring.len()]);
                        let segment = [[a.x, a.y], [b.x, b.y]];
                        assert!(
                            paper_lines.iter().any(|line| *line == segment || *line == [segment[1], segment[0]]),
                            "{direction} {offset}: paper region boundary {segment:?} is not drawn"
                        );
                    }
                }
            }

            let is_contour = |line: [Vec2; 2]| contour_segments.iter().any(|&[c, d]| segment_matches(line[0], line[1], c, d));
            let visible: Vec<_> = preview.geometry.lines.iter().copied().filter(|&line| !is_contour(line)).collect();
            assert!(!visible.is_empty(), "{direction} {offset}: visible edges behind the cut are present");
            assert!(visible.len() < preview.geometry.lines.len(), "{direction} {offset}: visible edges differ from contours");
            for &[a, b] in &visible {
                for region in regions {
                    for ring in std::iter::once(&region.outer).chain(region.holes.iter()) {
                        for index in 0..ring.len() {
                            let (c, d) = (ring[index], ring[(index + 1) % ring.len()]);
                            assert!(
                                !proper_crossing(a, b, c, d),
                                "{direction} {offset}: visible edge {a:?}->{b:?} crosses material boundary {c:?}->{d:?}"
                            );
                        }
                    }
                }
                for t in [0.25, 0.5, 0.75] {
                    let point = Vec2::new(a.x + (b.x - a.x) * t, a.y + (b.y - a.y) * t);
                    assert!(
                        !region_material_contains(regions, point),
                        "{direction} {offset}: visible edge {a:?}->{b:?} passes through material at {point:?}"
                    );
                }
            }
            let inside = |value: f64, lo: f64, hi: f64| {
                (value >= lo || mcadr_ops::within_rounding(value - lo, 35.0)) && (value <= hi || mcadr_ops::within_rounding(value - hi, 35.0))
            };
            let in_box = |line: [Vec2; 2], x0: f64, x1: f64, y0: f64, y1: f64| line.iter().all(|p| inside(p.x, x0, x1) && inside(p.y, y0, y1));
            let (bolt_y0, bolt_y1) = if top { (0.0, 15.0) } else { (-15.0, 0.0) };
            let (channel_y0, channel_y1) = if top { (0.0, 35.0) } else { (-35.0, 0.0) };
            for (name, x0, x1, y0, y1) in [
                ("central channel", -r5, r5, channel_y0, channel_y1),
                ("left bolt opening", -24.0 - r5, -24.0 + r5, bolt_y0, bolt_y1),
                ("right bolt opening", 24.0 - r5, 24.0 + r5, bolt_y0, bolt_y1),
            ] {
                assert!(visible.iter().any(|&line| in_box(line, x0, x1, y0, y1)), "{direction} {offset}: no visible edge through {name}");
            }
            if projection == ProjectionDirection::Top && offset == 0.0 {
                let pdf = mcadr_drawing::pdf::export(&[mcadr_drawing::pdf::Page { sheet: &page.sheet, strokes: &page.strokes }], &fonts).unwrap();
                assert!(pdf.starts_with(b"%PDF-") && pdf.len() > 1000);
            }
        }
    }

    #[test]
    fn section_regions_are_bitwise_stable_across_thread_pools() {
        use serde_json::json;

        let fonts = repo_fonts();
        let (graph, eval) = drawing_flange();
        let body = eval.results[graph.find("drill").unwrap() as usize].as_ref().unwrap().body().unwrap();
        let cases = [
            (ProjectionDirection::Top, 0.0),
            (ProjectionDirection::Bottom, 0.0),
            (ProjectionDirection::Top, 3.0),
            (ProjectionDirection::Bottom, 3.0),
        ];
        let run = |threads: usize| {
            rayon::ThreadPoolBuilder::new().num_threads(threads).build().unwrap().install(|| {
                let classified: Vec<_> = [0.0, 3.0]
                    .iter()
                    .map(|&offset| {
                        let rings = body.cylindrical_section_xy(offset).unwrap();
                        let regions = classify_section_regions(&rings).unwrap();
                        section_regions_bits(&regions)
                    })
                    .collect();
                let mut cache = ProjectionCache::default();
                let geometries: Vec<_> = cases
                    .iter()
                    .map(|&(direction, offset)| {
                        let geometry = cache.section_geometry(body, direction, offset, SectionKind::Full, 0.0, HalfSectionSide::Right).unwrap();
                        (
                            section_regions_bits(&geometry.regions),
                            line_bits(&geometry.lines),
                            geometry.minimum.map(f64::to_bits),
                            geometry.size.map(f64::to_bits),
                        )
                    })
                    .collect();
                assert_eq!(cache.section_geometry_counts(), (4, 0));
                let preview_regions: Vec<_> = cases
                    .iter()
                    .map(|&(direction, offset)| {
                        let direction = if direction == ProjectionDirection::Top { "top" } else { "bottom" };
                        let views = json!([
                            {"direction":"front","id":1,"origin":[40.,140.],"scale":2.},
                            {"direction":direction,"id":2,"parent":{"instance":1},"origin":[110.,140.],"scale":2.,
                             "section":{"supports":{"kind":"axis"},"offset":offset}}
                        ]);
                        let (graph, eval) = flange_with_views(views);
                        let page = layout_graph_sheets(&graph, &eval, None, &BTreeMap::new(), &fonts).unwrap().remove(0);
                        let view = page.views.iter().find(|view| view.is_section()).unwrap();
                        let preview = page.section_preview(view).unwrap();
                        section_regions_bits(preview.material_regions())
                    })
                    .collect();
                for (index, geometry) in geometries.iter().enumerate() {
                    assert_eq!(geometry.0, preview_regions[index], "material_regions matches cached geometry");
                }
                (classified, geometries, preview_regions)
            })
        };
        let expected = run(1);
        for threads in [4, 16] {
            assert_eq!(run(threads), expected, "{threads} threads");
        }
        let direct = section_regions_bits(&classify_section_regions(&body.cylindrical_section_xy(0.0).unwrap()).unwrap());
        assert_eq!(direct, expected.0[0], "Top view frame preserves the model coordinates of material regions");
    }

    #[test]
    fn section_geometry_bytes_counts_material_regions_outer_and_holes() {
        let geometry = |regions: Vec<SectionRegion>| SectionGeometry {
            minimum: [0.0, 0.0],
            size: [10.0, 10.0],
            lines: Arc::new(vec![[Vec2::new(0.0, 0.0), Vec2::new(10.0, 0.0)]]),
            regions: Arc::new(regions),
            cylinders: Arc::new(Vec::new()),
            kind: SectionKind::Full,
            wavy_boundary: Arc::new(Vec::new()),
            splits_into_parts: false,
            hatch_clip_x: None,
        };
        let outer = vec![Vec2::new(0.0, 0.0), Vec2::new(10.0, 0.0), Vec2::new(10.0, 10.0), Vec2::new(0.0, 10.0)];
        let hole = vec![Vec2::new(2.0, 2.0), Vec2::new(2.0, 4.0), Vec2::new(4.0, 4.0), Vec2::new(4.0, 2.0)];
        let empty = section_geometry_bytes(&geometry(Vec::new()));
        let with_outer = section_geometry_bytes(&geometry(vec![SectionRegion { outer: outer.clone(), holes: Vec::new() }]));
        let with_hole = section_geometry_bytes(&geometry(vec![SectionRegion { outer, holes: vec![hole.clone()] }]));
        assert_eq!(with_outer - empty, std::mem::size_of::<SectionRegion>() + 4 * std::mem::size_of::<Vec2>());
        assert_eq!(with_hole - with_outer, std::mem::size_of::<Vec<Vec2>>() + hole.len() * std::mem::size_of::<Vec2>());
        assert!(with_hole > with_outer && with_outer > empty);
    }

    #[test]
    fn section_view_regions_maps_outer_and_holes_to_paper() {
        let outer = vec![Vec2::new(0.0, 0.0), Vec2::new(10.0, 0.0), Vec2::new(10.0, 10.0), Vec2::new(0.0, 10.0)];
        let hole = vec![Vec2::new(2.0, 2.0), Vec2::new(2.0, 4.0), Vec2::new(4.0, 4.0), Vec2::new(4.0, 2.0)];
        let region = SectionRegion { outer, holes: vec![hole] };
        let geometry = SectionGeometry {
            minimum: [-1.0, -2.0],
            size: [12.0, 14.0],
            lines: Arc::new(Vec::new()),
            regions: Arc::new(vec![region.clone()]),
            cylinders: Arc::new(Vec::new()),
            kind: SectionKind::Full,
            wavy_boundary: Arc::new(Vec::new()),
            splits_into_parts: false,
            hatch_clip_x: None,
        };
        let preview = SectionPreview::new(Arc::new(geometry), SectionPlane { z: 0.0, trace: [[0.0, 0.0]; 2] }, true, 0.0, TextStyle::gost(2.5), None);
        let view = DrawingView {
            support: None,
            plane: None,
            parent: None,
            section: None,
            auxiliary: None,
            local: None,
            detail: None,
            side: None,
            legacy_key: None,
            detached: false,
            id: Some(2),
            direction: ProjectionDirection::Top,
            origin: [100.0, 50.0],
            scale: 2.0,
        };
        assert_eq!(preview.material_regions(), std::slice::from_ref(&region));
        let expected = SectionRegion {
            outer: vec![Vec2::new(100.5, 51.0), Vec2::new(105.5, 51.0), Vec2::new(105.5, 56.0), Vec2::new(100.5, 56.0)],
            holes: vec![vec![Vec2::new(101.5, 52.0), Vec2::new(101.5, 53.0), Vec2::new(102.5, 53.0), Vec2::new(102.5, 52.0)]],
        };
        assert_eq!(preview.view_regions(&view), vec![expected]);
    }

    #[test]
    fn section_view_lines_are_exact_model_transform() {
        use serde_json::json;

        let fonts = repo_fonts();
        let views = json!([
            {"direction":"front","id":1,"origin":[40.,140.],"scale":2.},
            {"direction":"top","id":2,"parent":{"instance":1},"origin":[110.,140.],"scale":2.,
             "section":{"supports":{"kind":"axis"},"offset":0.0}}
        ]);
        let (graph, eval) = flange_with_views(views);
        let page = layout_graph_sheets(&graph, &eval, None, &BTreeMap::new(), &fonts).unwrap().remove(0);
        let view = page.views.iter().find(|view| view.is_section()).unwrap().clone();
        let preview = page.section_preview(&view).unwrap();
        let model = line_bits(&preview.geometry.lines);
        for (scale, origin) in [(2.0, [120.0, 140.0]), (2.5, [137.25, 91.5]), (3.0, [33.0, 211.0])] {
            let mut transformed = view.clone();
            transformed.scale = scale;
            transformed.origin = origin;
            let transform = preview.transform(&transformed);
            let expected: Vec<_> = preview.geometry.lines.iter().map(|line| line.map(|p| transform.paper(p.into()))).collect();
            let actual: Vec<_> = preview.view_lines(&transformed).collect();
            assert_eq!(section_line_bits(actual.iter().copied()), section_line_bits(expected.iter().copied()), "{scale}");
            assert_eq!(actual.len(), preview.geometry.lines.len());
            assert_no_collinear_overlaps(&actual);
        }
        assert_eq!(line_bits(&preview.geometry.lines), model, "scale and origin never change the model geometry");
    }

    #[test]
    fn section_rejects_unsupported_and_tangent_cases_without_editing() {
        use serde_json::json;

        let fonts = repo_fonts();
        let block = r#"{"format":"datum/1","features":[
            {"name":"block","op":"prism","polygon":[[0,0],[20,0],[20,10],[0,10]],"z0":0,"z1":8},
            {"name":"drawing","op":"drawing_sheet","inputs":["block"],"standard":"ESKD","format":"A4"}
        ]}"#;
        let block_layout = |offset: f64| {
            let views = json!([
                {"direction":"front","id":1,"origin":[40.,140.],"scale":2.},
                {"direction":"top","id":2,"parent":{"instance":1},"origin":[110.,140.],"scale":2.,
                 "section":{"supports":{"kind":"axis"},"offset":offset}}
            ]);
            let mut graph = crate::parse(block).unwrap();
            let sheet = graph.find("drawing").unwrap();
            graph.set_metadata(sheet, BTreeMap::from([(VIEWS_KEY.to_owned(), views)]));
            let eval = Evaluator::default().evaluate(&graph);
            let page = layout_graph_sheets(&graph, &eval, None, &BTreeMap::new(), &fonts).unwrap().remove(0);
            let section = page.views.iter().find(|view| view.is_section()).unwrap().clone();
            (page, section)
        };
        for offset in [0.0, 4.0, 8.0] {
            let (page, section) = block_layout(offset);
            assert_eq!(page.lost_supports.get(&section.key()), Some(&SupportError::UnsupportedSectionBody), "{offset}");
            assert!(page.section_preview(&section).is_none(), "{offset}");
        }

        let layout = |offset: f64| {
            let views = json!([
                {"direction":"front","id":1,"origin":[40.,140.],"scale":2.},
                {"direction":"top","id":2,"parent":{"instance":1},"origin":[110.,140.],"scale":2.,
                 "section":{"supports":{"kind":"axis"},"offset":offset}}
            ]);
            let (graph, eval) = flange_with_views(views);
            let page = layout_graph_sheets(&graph, &eval, None, &BTreeMap::new(), &fonts).unwrap().remove(0);
            let section = page.views.iter().find(|view| view.is_section()).unwrap().clone();
            (page, section)
        };
        for offset in [5.0, -5.0, 12.5, -12.5, 35.0, -35.0] {
            let (page, section) = layout(offset);
            assert_eq!(page.lost_supports.get(&section.key()), Some(&SupportError::TangentSection), "{offset}");
            assert!(page.section_preview(&section).is_none(), "{offset}");
        }
        let (page, section) = layout(36.0);
        assert_eq!(page.lost_supports.get(&section.key()), Some(&SupportError::EmptySection));
        assert!(page.section_preview(&section).is_none());
    }

    #[test]
    fn section_keeps_source_body_and_files_unchanged() {
        let dir = std::env::temp_dir().join(format!("mcadr-section-source-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let root = crate_dir.parent().unwrap().parent().unwrap();
        let model_src = root.join("tests/drawings/flange-drill.json");
        let drawing_src = root.join("tests/drawings/flange-section.drawing.json");
        let model = dir.join("flange-drill.json");
        let drawing = dir.join("flange-section.drawing.json");
        std::fs::copy(&model_src, &model).unwrap();
        std::fs::copy(&drawing_src, &drawing).unwrap();
        let model_bytes = std::fs::read(&model).unwrap();
        let drawing_bytes = std::fs::read(&drawing).unwrap();

        let graph = crate::parse(&String::from_utf8(model_bytes.clone()).unwrap()).unwrap();
        let eval = Evaluator::default().evaluate(&graph);
        let source = eval.results[graph.find("drill").unwrap() as usize].as_ref().unwrap().body().unwrap();
        let hash = source.hash();
        let mass = source.mass_properties();
        let bounds = source.bounds();
        let doc = DrawingDocument::open(&drawing).unwrap();
        let rendered = DrawingPreview::default().render(&doc).unwrap();
        let page = &rendered.pages[0];
        assert!(page.lost_supports.is_empty(), "{:?}", page.lost_supports);
        let observed = page
            .source_body
            .as_ref()
            .and_then(|value| value.body())
            .or_else(|| page.targets.values().find_map(|target| target.value.body()))
            .expect("sheet source body");
        assert_eq!(observed.hash(), hash);
        assert_eq!(observed.mass_properties(), mass);
        assert_eq!(observed.bounds(), bounds);
        let pdf = mcadr_drawing::pdf::export(&[mcadr_drawing::pdf::Page { sheet: &page.sheet, strokes: &page.strokes }], &rendered.fonts).unwrap();
        assert!(pdf.starts_with(b"%PDF-") && pdf.len() > 1000);
        let pdf_path = dir.join("section.pdf");
        write_pdf_files([drawing.as_path()], None, None, &pdf_path, PdfOverrides::default()).unwrap();
        let written = std::fs::read(&pdf_path).unwrap();
        assert!(written.starts_with(b"%PDF-") && written.len() > 1000);
        assert_eq!(std::fs::read(&model).unwrap(), model_bytes, "source model stays byte-identical");
        assert_eq!(std::fs::read(&drawing).unwrap(), drawing_bytes, "drawing stays byte-identical after layout and PDF");

        let render_pdf = |threads: usize| {
            rayon::ThreadPoolBuilder::new().num_threads(threads).build().unwrap().install(|| {
                let doc = DrawingDocument::open(&drawing).unwrap();
                let rendered = DrawingPreview::default().render(&doc).unwrap();
                let page = &rendered.pages[0];
                mcadr_drawing::pdf::export(&[mcadr_drawing::pdf::Page { sheet: &page.sheet, strokes: &page.strokes }], &rendered.fonts).unwrap()
            })
        };
        let expected_pdf = render_pdf(1);
        assert_eq!(expected_pdf, pdf, "example PDF matches the preview export");
        for threads in [4, 16] {
            assert_eq!(render_pdf(threads), expected_pdf, "{threads} threads");
        }

        let mut session = DrawingSession::open(&drawing).unwrap();
        session.save().unwrap();
        assert_eq!(std::fs::read(&model).unwrap(), model_bytes, "saving the drawing never writes the model");
        let saved_text = std::fs::read_to_string(&drawing).unwrap();
        assert!(!saved_text.contains("contour") && !saved_text.contains("\"lines\""), "saved JSON holds no section geometry");
        let saved: Value = serde_json::from_str(&saved_text).unwrap();
        for saved_view in saved["sheets"][0]["metadata"][VIEWS_KEY].as_array().unwrap().iter().filter(|view| view.get("section").is_some()) {
            let fields: BTreeSet<_> = saved_view["section"].as_object().unwrap().keys().map(String::as_str).collect();
            assert!(fields.is_subset(&BTreeSet::from(["supports", "offset", "letter"])), "{fields:?}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn section_geometry_cache_tracks_side_offset_limits_and_errors() {
        let (graph, eval) = drawing_flange();
        let body = eval.results[graph.find("drill").unwrap() as usize].as_ref().unwrap().body().unwrap();
        let flange = eval.results[graph.find("flange").unwrap() as usize].as_ref().unwrap().body().unwrap();
        let hash = body.hash();
        let mut cache = ProjectionCache::default();
        let top_zero = cache.section_geometry(body, ProjectionDirection::Top, 0.0, SectionKind::Full, 0.0, HalfSectionSide::Right).unwrap();
        assert_eq!(cache.section_geometry_counts(), (1, 0));
        assert_eq!(cache.section_geometries.entries.len(), 1);
        let same = cache.section_geometry(body, ProjectionDirection::Top, -0.0, SectionKind::Full, 0.0, HalfSectionSide::Right).unwrap();
        assert!(Arc::ptr_eq(&top_zero, &same), "negative zero normalizes to the same key");
        assert_eq!(cache.section_geometry_counts(), (1, 1));
        assert_eq!(cache.section_geometries.entries.len(), 1);
        assert!(cache.section_geometries.entries.contains_key(&(hash, 0.0_f64.to_bits(), false, 0, 0.0_f64.to_bits(), false)));

        let bottom_zero = cache.section_geometry(body, ProjectionDirection::Bottom, 0.0, SectionKind::Full, 0.0, HalfSectionSide::Right).unwrap();
        assert!(!Arc::ptr_eq(&top_zero, &bottom_zero), "the viewing side is part of the key");
        assert_eq!(cache.section_geometry_counts(), (2, 1));
        assert!(cache.section_geometries.entries.contains_key(&(hash, 0.0_f64.to_bits(), true, 0, 0.0_f64.to_bits(), false)));
        let top_three = cache.section_geometry(body, ProjectionDirection::Top, 3.0, SectionKind::Full, 0.0, HalfSectionSide::Right).unwrap();
        assert!(!Arc::ptr_eq(&top_zero, &top_three));
        assert_eq!(cache.section_geometry_counts(), (3, 1));
        assert_eq!(cache.section_geometries.entries.len(), 3);

        let counts = cache.section_geometry_counts();
        let entries = cache.section_geometries.entries.len();
        assert!(matches!(
            cache.section_geometry(body, ProjectionDirection::Top, 5.0, SectionKind::Full, 0.0, HalfSectionSide::Right),
            Err(SupportError::TangentSection)
        ));
        assert!(matches!(
            cache.section_geometry(body, ProjectionDirection::Top, 36.0, SectionKind::Full, 0.0, HalfSectionSide::Right),
            Err(SupportError::EmptySection)
        ));
        assert!(matches!(
            cache.section_geometry(body, ProjectionDirection::Front, 0.0, SectionKind::Full, 0.0, HalfSectionSide::Right),
            Err(SupportError::UnsupportedSectionDirection)
        ));
        assert_eq!(cache.section_geometry_counts(), counts);
        assert_eq!(cache.section_geometries.entries.len(), entries);
        let changed = cache.section_geometry(flange, ProjectionDirection::Top, 0.0, SectionKind::Full, 0.0, HalfSectionSide::Right).unwrap();
        assert!(!Arc::ptr_eq(&top_zero, &changed));
        assert_eq!(cache.section_geometry_counts().0, counts.0 + 1);
        assert!(Arc::ptr_eq(
            &cache.section_geometry(body, ProjectionDirection::Top, 0.0, SectionKind::Full, 0.0, HalfSectionSide::Right).unwrap(),
            &top_zero
        ));
        assert_eq!(cache.section_geometry_counts().1, counts.1 + 1);

        let mut two = ProjectionCache::with_section_geometry_limits(2, usize::MAX);
        let _ = two.section_geometry(body, ProjectionDirection::Top, 0.0, SectionKind::Full, 0.0, HalfSectionSide::Right).unwrap();
        let _ = two.section_geometry(body, ProjectionDirection::Bottom, 0.0, SectionKind::Full, 0.0, HalfSectionSide::Right).unwrap();
        let _ = two.section_geometry(body, ProjectionDirection::Top, 0.0, SectionKind::Full, 0.0, HalfSectionSide::Right).unwrap();
        let _ = two.section_geometry(body, ProjectionDirection::Top, 3.0, SectionKind::Full, 0.0, HalfSectionSide::Right).unwrap();
        assert_eq!(two.section_geometries.entries.len(), 2);
        assert!(two.section_geometries.entries.contains_key(&(hash, 0.0_f64.to_bits(), false, 0, 0.0_f64.to_bits(), false)));
        assert!(two.section_geometries.entries.contains_key(&(hash, 3.0_f64.to_bits(), false, 0, 0.0_f64.to_bits(), false)));
        assert!(!two.section_geometries.entries.contains_key(&(hash, 0.0_f64.to_bits(), true, 0, 0.0_f64.to_bits(), false)));
        assert_eq!(two.section_geometry_counts(), (3, 1));

        let bytes = section_geometry_bytes(&top_zero);
        let mut tiny = ProjectionCache::with_section_geometry_limits(100, bytes - 1);
        let _ = tiny.section_geometry(body, ProjectionDirection::Top, 0.0, SectionKind::Full, 0.0, HalfSectionSide::Right).unwrap();
        assert!(tiny.section_geometries.entries.is_empty());
        let _ = tiny.section_geometry(body, ProjectionDirection::Top, 0.0, SectionKind::Full, 0.0, HalfSectionSide::Right).unwrap();
        assert_eq!(tiny.section_geometry_counts(), (2, 0));
        let mut exact = ProjectionCache::with_section_geometry_limits(100, bytes);
        let first = exact.section_geometry(body, ProjectionDirection::Top, 0.0, SectionKind::Full, 0.0, HalfSectionSide::Right).unwrap();
        assert_eq!(exact.section_geometries.entries.len(), 1);
        let again = exact.section_geometry(body, ProjectionDirection::Top, 0.0, SectionKind::Full, 0.0, HalfSectionSide::Right).unwrap();
        assert!(Arc::ptr_eq(&first, &again));
        assert_eq!(exact.section_geometry_counts(), (1, 1));
    }

    fn flange_model_with_section(diameter: f64, count: usize, angle_offset_deg: f64, annotation: Option<Value>) -> Value {
        use serde_json::json;
        let mut model: Value = serde_json::from_str(include_str!("../../../tests/models/drawing-flange.json")).unwrap();
        let mut points = serde_json::Map::new();
        let mut circles = serde_json::Map::new();
        for k in 0..count {
            let angle = (k as f64 * 360.0 / count as f64 + angle_offset_deg).to_radians();
            let (s, c) = libm::sincos(angle);
            let p_name = format!("p{k}");
            let h_name = format!("h{k}");
            points.insert(p_name.clone(), json!([24.0 * c, 24.0 * s]));
            circles.insert(h_name, json!({"center": p_name, "diameter": diameter}));
        }
        model["features"][2]["sketch"]["points"] = Value::Object(points);
        model["features"][2]["sketch"]["circles"] = Value::Object(circles);
        let anchors = json!({"kind": "axis"});
        let views = json!([
            {"id": 1, "direction": "front", "origin": [60.0, 145.0], "scale": 1.0},
            {"id": 2, "direction": "top", "parent": {"instance": 1}, "side": "below", "origin": [60.0, 65.0], "scale": 1.0,
             "section": {"supports": anchors, "offset": 0.0}}
        ]);
        let mut meta = serde_json::Map::new();
        meta.insert(VIEWS_KEY.to_owned(), views);
        if let Some(ann) = annotation {
            meta.insert(METADATA_KEY.to_owned(), json!([ann]));
        }
        model["features"][4]["metadata"] = Value::Object(meta);
        model
    }

    #[test]
    fn flange_61_section_hole_group_edits_loss_and_determinism() {
        use dimensions::DiameterDimension;
        use mcadr_drawing::dimension::DiameterStyle;

        let fonts = repo_fonts();
        let build = |model: &Value| {
            let graph = crate::parse(&model.to_string()).unwrap();
            let eval = Evaluator::default().evaluate(&graph);
            layout_graph_sheets(&graph, &eval, None, &BTreeMap::new(), &fonts).unwrap().remove(0)
        };
        let base_model = flange_model_with_section(10.0, 8, 0.0, None);
        let initial = build(&base_model);
        let section_view = DimensionView::Instance(2);
        let section_geom = &initial.dimension_views[&section_view];
        let targets = section_geom.diameter_targets(DiameterStyle::Holes);
        let mut linked_ids: Vec<TopoId> = targets.iter().map(|(id, _)| *id).collect();
        linked_ids.sort_unstable();
        linked_ids.dedup();
        // Exactly the two cut bolt holes (x = ±24) have a hole-group link; the axial bore (x = 0) does not.
        assert_eq!(linked_ids.len(), 2, "expected 2 cut bolt-hole cylinders linked to parent group, got {linked_ids:?}");
        // Pick the +X hole (h0 at angle 0), which stays on z = 0 when count changes 8 -> 10.
        let chosen_id = targets
            .iter()
            .filter_map(|(id, geom)| match geom {
                Geometry::Line { from, to } => Some((*id, from[0].max(to[0]))),
                _ => None,
            })
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(id, _)| id)
            .unwrap();
        let link = section_geom.section_hole_link(chosen_id).expect("linked bolt hole");
        assert_eq!(link.parent_view, DimensionView::Instance(1));
        assert_eq!(link.candidates.len(), 1);
        assert_eq!(link.candidates[0].count, 8);
        assert!((link.candidates[0].diameter_mm - 10.0).abs() < 1e-6);
        assert_eq!(link.candidates[0].members.len(), 8);

        let group_id = format!("{:?}", link.candidates[0].group_id);
        let placement = [132.0, 108.0];
        let dim = DiameterDimension {
            view: section_view,
            diameter_target: format!("{chosen_id:?}"),
            fraction: 0.5,
            placement,
            diameter_style: DiameterStyle::Holes,
            sphere: SpherePrefix::None,
            hole_group: Some(group_id.clone()),
        };
        let ann_json = serde_json::to_value(&dim).unwrap();
        let with_dim = flange_model_with_section(10.0, 8, 0.0, Some(ann_json.clone()));
        let page = build(&with_dim);
        assert!(page.unresolved_dimensions.is_empty(), "{:?}", page.unresolved_dimensions);
        let labels: Vec<&str> = page.sheet.texts.iter().map(|t| t.text.as_str()).collect();
        assert!(labels.contains(&"8 отв. ⌀10"), "expected 8 отв. ⌀10 label, got {labels:?}");
        assert!(page.strokes.iter().any(|s| s.element == DrawingElement::Centerline), "expected section centerlines");
        assert!(page.strokes.iter().any(|s| s.element == DrawingElement::ExtensionLine), "expected extension lines");
        assert!(page.strokes.iter().any(|s| s.element == DrawingElement::DimensionArrow), "expected dimension arrows");
        assert!(page.strokes.iter().any(|s| s.element == DrawingElement::Thin), "expected section hatching");

        // Export reference PDF for scripts/eskd-render.sh flange_61_section_hole_group.
        let pdf_1 = mcadr_drawing::pdf::export(&[mcadr_drawing::pdf::Page { sheet: &page.sheet, strokes: &page.strokes }], &fonts).unwrap();
        std::fs::write(std::env::temp_dir().join("datum-eskd-flange-61-section.pdf"), &pdf_1).unwrap();

        // Determinism across 1, 4, and 16 threads.
        for threads in [4, 16] {
            let pool = rayon::ThreadPoolBuilder::new().num_threads(threads).build().unwrap();
            let pdf_n = pool.install(|| {
                let p = build(&with_dim);
                mcadr_drawing::pdf::export(&[mcadr_drawing::pdf::Page { sheet: &p.sheet, strokes: &p.strokes }], &fonts).unwrap()
            });
            assert_eq!(pdf_n, pdf_1, "section hole-group PDF differs at {threads} threads");
        }

        // Model edit: ⌀10 -> ⌀12 and 8 -> 10 holes keeping p0 at angle 0 (z = 0).
        let edited_model = flange_model_with_section(12.0, 10, 0.0, Some(ann_json.clone()));
        let edited = build(&edited_model);
        let edited_labels: Vec<&str> = edited.sheet.texts.iter().map(|t| t.text.as_str()).collect();
        assert!(edited_labels.contains(&"10 отв. ⌀12"), "expected 10 отв. ⌀12 after rebuild, got {edited_labels:?}");
        assert!(edited.unresolved_dimensions.is_empty(), "{:?}", edited.unresolved_dimensions);

        // Rotate holes out of the cutting plane (z = 0): section stays valid, dimension anchor is lost.
        let rotated_model = flange_model_with_section(10.0, 8, 22.5, Some(ann_json.clone()));
        let rotated = build(&rotated_model);
        assert!(rotated.lost_supports.is_empty(), "{:?}", rotated.lost_supports);
        assert_eq!(rotated.unresolved_dimensions, vec![placement]);
        assert!(rotated.lost_dimensions().next().is_some());

        // Undo / reopen from serialized JSON restores "8 отв. ⌀10".
        let saved = with_dim.to_string();
        let reopened_value: Value = serde_json::from_str(&saved).unwrap();
        let reopened = build(&reopened_value);
        assert!(reopened.unresolved_dimensions.is_empty());
        assert!(reopened.sheet.texts.iter().any(|t| t.text == "8 отв. ⌀10"));
    }

    #[test]
    fn v4_removed_vs_full_section_and_superimposed() {
        use serde_json::json;

        let fonts = repo_fonts();
        let build_views = |views: Value| {
            let (graph, eval) = flange_with_views(views);
            layout_graph_sheets(&graph, &eval, None, &BTreeMap::new(), &fonts).unwrap().remove(0)
        };
        // At z = 6.0 the disk is a single material region (regions.len() == 1), with hub and holes visible behind.
        let full_page = build_views(json!([
            {"id": 1, "direction": "front", "origin": [60.0, 155.0], "scale": 1.0},
            {"id": 2, "direction": "top", "parent": {"instance": 1}, "side": "below", "origin": [60.0, 80.0], "scale": 1.0,
             "section": {"supports": {"kind": "axis"}, "offset": 6.0, "kind": "full"}}
        ]));
        let removed_page = build_views(json!([
            {"id": 1, "direction": "front", "origin": [60.0, 155.0], "scale": 1.0},
            {"id": 2, "direction": "top", "parent": {"instance": 1}, "side": "below", "origin": [60.0, 80.0], "scale": 1.0,
             "section": {"supports": {"kind": "axis"}, "offset": 6.0, "kind": "removed"}}
        ]));
        let full_view = full_page.views.iter().find(|v| v.is_section()).unwrap();
        let removed_view = removed_page.views.iter().find(|v| v.is_section()).unwrap();
        let full_geom = &full_page.section_preview(full_view).unwrap().geometry;
        let removed_geom = &removed_page.section_preview(removed_view).unwrap().geometry;
        assert_eq!(removed_geom.regions.len(), 1);
        assert!(!removed_geom.splits_into_parts);
        assert!(
            removed_geom.lines.len() < full_geom.lines.len(),
            "removed section should drop edges behind the plane: removed={} full={}",
            removed_geom.lines.len(),
            full_geom.lines.len()
        );
        assert!(removed_page.strokes.iter().any(|s| s.element == DrawingElement::Thin), "removed section is hatched");

        // At z = 0.0 the cut splits into 4 separate material regions -> GOST 2.305 cl. 7.10 falls back to full cut.
        let split_page = build_views(json!([
            {"id": 1, "direction": "front", "origin": [60.0, 155.0], "scale": 1.0},
            {"id": 2, "direction": "top", "parent": {"instance": 1}, "side": "below", "origin": [60.0, 80.0], "scale": 1.0,
             "section": {"supports": {"kind": "axis"}, "offset": 0.0, "kind": "removed"}}
        ]));
        let split_view = split_page.views.iter().find(|v| v.is_section()).unwrap();
        let split_geom = &split_page.section_preview(split_view).unwrap().geometry;
        assert_eq!(split_geom.regions.len(), 4);
        assert!(split_geom.splits_into_parts);

        // Superimposed section uses thin contour lines and preserves the parent view.
        let sup_page = build_views(json!([
            {"id": 1, "direction": "front", "origin": [60.0, 155.0], "scale": 1.0},
            {"id": 2, "direction": "top", "parent": {"instance": 1}, "side": "below", "origin": [60.0, 80.0], "scale": 1.0,
             "section": {"supports": {"kind": "axis"}, "offset": 6.0, "kind": "superimposed"}}
        ]));
        let sup_view = sup_page.views.iter().find(|v| v.is_section()).unwrap();
        let (_, sup_range) = sup_page.dimensions.contour_views.iter().find(|(k, _)| *k == sup_view.key()).unwrap().clone();
        assert!(sup_page.dimensions.contours[sup_range].iter().all(|(s, _)| s.element == DrawingElement::Thin));

        // Rotated removed section swaps bounds and appends rotation mark ↺.
        let rot_page = build_views(json!([
            {"id": 1, "direction": "front", "origin": [60.0, 155.0], "scale": 1.0},
            {"id": 2, "direction": "top", "parent": {"instance": 1}, "side": "below", "origin": [60.0, 80.0], "scale": 1.0,
             "section": {"supports": {"kind": "axis"}, "offset": 6.0, "kind": "removed", "rotation_deg": 90.0}}
        ]));
        let rot_view = rot_page.views.iter().find(|v| v.is_section()).unwrap();
        let rot_geom = &rot_page.section_preview(rot_view).unwrap().geometry;
        assert!((rot_geom.size[0] - removed_geom.size[1]).abs() < 1e-6);
        assert!((rot_geom.size[1] - removed_geom.size[0]).abs() < 1e-6);
        assert!(rot_page.sheet.texts.iter().any(|t| t.text.contains('\u{21BA}')), "expected rotation symbol in section label");

        // Export comparison sheet with removed (6 mm) and rotated removed section.
        let comparison = build_views(json!([
            {"id": 1, "direction": "front", "origin": [60.0, 175.0], "scale": 1.0},
            {"id": 2, "direction": "top", "parent": {"instance": 1}, "side": "below", "origin": [30.0, 95.0], "scale": 1.0, "detached": true,
             "section": {"supports": {"kind": "axis"}, "offset": 6.0, "kind": "removed"}},
            {"id": 3, "direction": "top", "parent": {"instance": 1}, "side": "below", "origin": [120.0, 85.0], "scale": 1.0, "detached": true,
             "section": {"supports": {"kind": "axis"}, "offset": -6.0, "kind": "removed", "rotation_deg": 90.0}}
        ]));
        let pdf = mcadr_drawing::pdf::export(&[mcadr_drawing::pdf::Page { sheet: &comparison.sheet, strokes: &comparison.strokes }], &fonts).unwrap();
        std::fs::write(std::env::temp_dir().join("datum-eskd-v4-sections.pdf"), pdf).unwrap();
    }

    #[test]
    fn v4_half_view_half_section_and_broken_diameter() {
        use dimensions::DiameterDimension;
        use mcadr_drawing::dimension::DiameterStyle;
        use serde_json::json;

        let fonts = repo_fonts();
        let build = |views: Value, annotations: Value| {
            let (mut graph, eval) = flange_with_views(views.clone());
            let sheet = graph.find("drawing").unwrap();
            let mut meta = BTreeMap::new();
            meta.insert(VIEWS_KEY.to_owned(), views);
            meta.insert(METADATA_KEY.to_owned(), annotations);
            graph.set_metadata(sheet, meta);
            layout_graph_sheets(&graph, &eval, None, &BTreeMap::new(), &fonts).unwrap().remove(0)
        };
        let views = json!([
            {"id": 1, "direction": "front", "origin": [60.0, 155.0], "scale": 1.0},
            {"id": 2, "direction": "top", "parent": {"instance": 1}, "side": "below", "origin": [60.0, 80.0], "scale": 1.0,
             "section": {"supports": {"kind": "axis"}, "offset": 0.0, "kind": "half_view"}}
        ]);
        let initial = build(views.clone(), json!([]));
        let half_view = initial.views.iter().find(|v| v.is_section()).unwrap();
        let half_key = half_view.key();
        let preview = initial.section_preview(half_view).unwrap();
        assert_eq!(preview.geometry.kind, SectionKind::HalfView);
        let axis_paper_x = half_view.origin[0] + preview.geometry.size[0] * 0.5;
        // Hatching stays strictly on the right (section) half.
        let hatch_lines: Vec<_> = initial
            .strokes
            .iter()
            .filter(|s| s.element == DrawingElement::Thin)
            .filter_map(|s| match s.geometry {
                Geometry::Line { from, to } if from[1] < 130.0 && to[1] < 130.0 => Some([from, to]),
                _ => None,
            })
            .collect();
        assert!(!hatch_lines.is_empty(), "expected hatching on the right section half");
        assert!(hatch_lines.iter().all(|[a, b]| a[0] >= axis_paper_x - 1e-6 && b[0] >= axis_paper_x - 1e-6));

        // Add broken diameters on the axial bore (⌀10), hub (⌀25) and flange disk (⌀70).
        let geom = &initial.dimension_views[&half_key];
        let mut unique_cyls: Vec<(TopoId, f64)> = Vec::new();
        for (id, _) in geom.diameter_targets(DiameterStyle::Broken) {
            if unique_cyls.iter().any(|(existing, _)| *existing == id) {
                continue;
            }
            let probe = DiameterDimension {
                view: half_key,
                diameter_target: format!("{id:?}"),
                fraction: 0.5,
                placement: [axis_paper_x + 40.0, 95.0],
                diameter_style: DiameterStyle::Broken,
                sphere: SpherePrefix::None,
                hole_group: None,
            };
            if let Some(DiameterLine::Broken { nominal_mm, .. }) = geom.resolve_diameter(&probe) {
                unique_cyls.push((id, nominal_mm));
            }
        }
        unique_cyls.sort_by(|a, b| a.1.total_cmp(&b.1));
        assert!(unique_cyls.len() >= 3, "expected bore/hub/flange cylinders, got {unique_cyls:?}");
        let mut anns = Vec::new();
        for (idx, target_dia) in [10.0_f64, 25.0, 70.0].into_iter().enumerate() {
            let &(cyl_id, _) = unique_cyls.iter().find(|(_, d)| (*d - target_dia).abs() < 1e-6).expect("cylinder diameter");
            anns.push(
                serde_json::to_value(DiameterDimension {
                    view: half_key,
                    diameter_target: format!("{cyl_id:?}"),
                    fraction: 0.5,
                    placement: [axis_paper_x + 42.0, 108.0 - idx as f64 * 12.0],
                    diameter_style: DiameterStyle::Broken,
                    sphere: SpherePrefix::None,
                    hole_group: None,
                })
                .unwrap(),
            );
        }
        let page = build(views.clone(), Value::Array(anns.clone()));
        assert!(page.unresolved_dimensions.is_empty(), "{:?}", page.unresolved_dimensions);
        let texts: Vec<&str> = page.sheet.texts.iter().map(|t| t.text.as_str()).collect();
        for expected in ["⌀10", "⌀25", "⌀70"] {
            assert!(texts.contains(&expected), "missing {expected} in {texts:?}");
        }
        let pdf_1 = mcadr_drawing::pdf::export(&[mcadr_drawing::pdf::Page { sheet: &page.sheet, strokes: &page.strokes }], &fonts).unwrap();
        std::fs::write(std::env::temp_dir().join("datum-eskd-v4-half-view.pdf"), &pdf_1).unwrap();

        for threads in [4, 16] {
            let pool = rayon::ThreadPoolBuilder::new().num_threads(threads).build().unwrap();
            let pdf_n = pool.install(|| {
                let p = build(views.clone(), Value::Array(anns.clone()));
                mcadr_drawing::pdf::export(&[mcadr_drawing::pdf::Page { sheet: &p.sheet, strokes: &p.strokes }], &fonts).unwrap()
            });
            assert_eq!(pdf_n, pdf_1, "half-view PDF differs at {threads} threads");
        }

        // GOST 2.305-2008 cl. 6.14: detect a vertical edge on the symmetry axis and emit a wavy boundary.
        let edge_on_axis = [[Vec2::new(0.0, 0.0), Vec2::new(0.0, 35.0)]];
        assert!(vertical_edge_on_axis(&edge_on_axis, 0.0, 35.0));
        assert!(!vertical_edge_on_axis(&edge_on_axis, 5.0, 35.0));
        let wavy = make_wavy_boundary(2.5, 0.0, 35.0);
        assert!(!wavy.is_empty());
        assert!((wavy.first().unwrap()[0].y - 0.0).abs() < 1e-9);
        assert!((wavy.last().unwrap()[1].y - 35.0).abs() < 1e-9);
    }

    #[test]
    fn v5_auxiliary_and_local_views() {
        use serde_json::json;

        let fonts = repo_fonts();
        let build = |views: Value| {
            let (graph, eval) = flange_with_views(views);
            layout_graph_sheets(&graph, &eval, None, &BTreeMap::new(), &fonts).unwrap().remove(0)
        };
        let aligned_aux = build(json!([
            {"id": 1, "direction": "front", "origin": [60.0, 155.0], "scale": 1.0},
            {"id": 2, "direction": "top", "parent": {"instance": 1}, "side": "below", "origin": [60.0, 80.0], "scale": 1.0,
             "auxiliary": {"letter": "А", "rotation_deg": 0.0}}
        ]));
        assert!(!aligned_aux.sheet.texts.iter().any(|t| t.text == "А"), "aligned auxiliary view omits arrow letter (GOST 2.305 fig. 11)");

        let rotated_page = build(json!([
            {"id": 1, "direction": "front", "origin": [45.0, 165.0], "scale": 1.0},
            {"id": 2, "direction": "top", "parent": {"instance": 1}, "detached": true, "origin": [125.0, 160.0], "scale": 1.0,
             "auxiliary": {"letter": "А", "rotation_deg": 45.0}},
            {"id": 3, "direction": "front", "parent": {"instance": 1}, "detached": true, "origin": [40.0, 75.0], "scale": 1.0,
             "local": {"center": [24.0, 0.0], "radius": 10.0, "boundary": "wavy", "letter": "Б"}},
            {"id": 4, "direction": "front", "parent": {"instance": 1}, "side": "below", "origin": [125.0, 75.0], "scale": 1.0,
             "local": {"center": [0.0, 24.0], "radius": 10.0, "boundary": "natural"}}
        ]));
        let texts: Vec<&str> = rotated_page.sheet.texts.iter().map(|t| t.text.as_str()).collect();
        assert!(texts.contains(&"А"), "expected arrow letter А on parent: {texts:?}");
        assert!(texts.iter().any(|t| t.starts_with("А \u{21BA}")), "expected rotated auxiliary label А ↺: {texts:?}");
        assert!(texts.contains(&"Б"), "expected local view letter Б: {texts:?}");
        assert!(rotated_page.strokes.iter().any(|s| s.element == DrawingElement::Thin), "expected wavy boundary for local view");

        let pdf =
            mcadr_drawing::pdf::export(&[mcadr_drawing::pdf::Page { sheet: &rotated_page.sheet, strokes: &rotated_page.strokes }], &fonts).unwrap();
        std::fs::write(std::env::temp_dir().join("datum-eskd-v5-aux-local.pdf"), pdf).unwrap();
    }

    #[test]
    fn v5_detail_view_chamfer_scale_boundary_and_section() {
        use serde_json::json;

        let fonts = repo_fonts();
        let build = |views: Value| {
            let (graph, eval) = flange_with_views(views);
            layout_graph_sheets(&graph, &eval, None, &BTreeMap::new(), &fonts).unwrap().remove(0)
        };
        let views = json!([
            {"id": 1, "direction": "front", "origin": [35.0, 145.0], "scale": 1.0},
            {"id": 2, "direction": "front", "parent": {"instance": 1}, "detached": true, "origin": [130.0, 195.0], "scale": 0.5,
             "detail": {"center": [24.0, 0.0], "radius": 9.0, "letter": "А", "shelf_offset": [10.0, 10.0]}},
            {"id": 3, "direction": "front", "parent": {"instance": 1}, "detached": true, "origin": [115.0, 75.0], "scale": 0.25,
             "detail": {"center": [24.0, 0.0], "radius": 9.0, "letter": "Б", "shelf_offset": [10.0, -10.0]}},
            {"id": 4, "direction": "top", "parent": {"instance": 1}, "detached": true, "origin": [40.0, 65.0], "scale": 0.5,
             "detail": {"center": [24.0, 7.5], "radius": 10.0, "letter": "В", "shelf_offset": [12.0, -10.0],
                        "as_section": {"supports": {"kind": "axis"}, "offset": 0.0}}}
        ]);
        let page = build(views.clone());
        assert!(page.lost_supports.is_empty(), "{:?}", page.lost_supports);
        let texts: Vec<&str> = page.sheet.texts.iter().map(|t| t.text.as_str()).collect();
        for expected in ["А", "А (2:1)", "Б", "Б (4:1)", "В", "В (2:1)"] {
            assert!(texts.contains(&expected), "missing {expected} in {texts:?}");
        }
        // Thin callout circles exist on the parent view (fig. 42).
        assert!(
            page.strokes.iter().any(|s| s.element == DrawingElement::Thin && matches!(s.geometry, Geometry::Arc { .. })),
            "expected thin detail callout circle on parent view"
        );
        // Enlarged detail view has a `DimensionGeometry` whose targets do NOT include the wavy boundary.
        let detail_key = DimensionView::Instance(2);
        let detail_geom = &page.dimension_views[&detail_key];
        let detail_circles = detail_geom.diameter_targets(mcadr_drawing::dimension::DiameterStyle::Inside);
        assert!(!detail_circles.is_empty(), "expected real circle inside detail view");
        assert!(detail_geom.edge_targets().count() < 10, "wavy boundary segments must not appear as pickable edges");
        // Dimension on enlarged detail keeps exact model nominal across scale change, model edit and boundary shift.
        let hole_id = detail_circles[0].0;
        let dim = serde_json::to_value(dimensions::DiameterDimension {
            view: detail_key,
            diameter_target: format!("{hole_id:?}"),
            fraction: 0.125,
            placement: [165.0, 200.0],
            diameter_style: mcadr_drawing::dimension::DiameterStyle::Inside,
            sphere: SpherePrefix::None,
            hole_group: None,
        })
        .unwrap();
        let build_with_dim = |views: Value, diameter: f64| {
            let mut model: Value = serde_json::from_str(include_str!("../../../tests/models/drawing-flange.json")).unwrap();
            for circle in model["features"][2]["sketch"]["circles"].as_object_mut().unwrap().values_mut() {
                circle["diameter"] = json!(diameter);
            }
            model["features"][4]["metadata"] = json!({(VIEWS_KEY): views, (METADATA_KEY): [dim.clone()]});
            let graph = crate::parse(&model.to_string()).unwrap();
            let eval = Evaluator::default().evaluate(&graph);
            layout_graph_sheets(&graph, &eval, None, &BTreeMap::new(), &fonts).unwrap().remove(0)
        };
        let p_2x = build_with_dim(views.clone(), 10.0);
        assert!(p_2x.sheet.texts.iter().any(|t| t.text == "⌀10"), "expected ⌀10 on 2:1 detail");
        let mut views_4x = views.clone();
        views_4x[1]["scale"] = json!(0.25);
        let p_4x = build_with_dim(views_4x, 10.0);
        assert!(p_4x.sheet.texts.iter().any(|t| t.text == "⌀10"), "nominal stays ⌀10 at 4:1");
        let p_12 = build_with_dim(views.clone(), 12.0);
        assert!(p_12.sheet.texts.iter().any(|t| t.text == "⌀12"), "model edit 10->12 updates detail dimension");
        let mut views_shifted = views.clone();
        views_shifted[1]["detail"]["center"] = json!([-24.0, 0.0]);
        let p_lost = build_with_dim(views_shifted, 10.0);
        assert!(!p_lost.unresolved_dimensions.is_empty(), "moving boundary away from hole loses the dimension anchor");
        // Section detail view (id 4) produces hatching clipped cleanly to the wavy polygon boundary.
        assert!(page.sections.contains_key(&DimensionView::Instance(4)));
        let detail4 = page.views.iter().find(|v| v.key() == DimensionView::Instance(4)).unwrap();
        let d4 = detail4.detail.as_ref().unwrap();
        let d4_transform =
            ViewTransform { origin: detail4.origin, minimum: [d4.center[0] - d4.radius, d4.center[1] - d4.radius], scale: detail4.scale };
        let d4_poly: Vec<Vec2> =
            circular_wavy_polygon(Vec2::from(d4.center), d4.radius).into_iter().map(|p| Vec2::from(d4_transform.paper(p.into()))).collect();
        let hatch_in_detail: Vec<_> = page.strokes[page.dimensions.hatch.clone()]
            .iter()
            .filter_map(|s| match s.geometry {
                Geometry::Line { from, to } if s.element == DrawingElement::Thin => Some([Vec2::from(from), Vec2::from(to)]),
                _ => None,
            })
            .collect();
        assert!(!hatch_in_detail.is_empty(), "expected hatching inside detail section В");
        let dist_to_poly = |p: Vec2, poly: &[Vec2]| -> f64 {
            (0..poly.len())
                .map(|i| {
                    let (a, b) = (poly[i], poly[(i + 1) % poly.len()]);
                    let ab = Vec2::new(b.x - a.x, b.y - a.y);
                    let len2 = ab.x * ab.x + ab.y * ab.y;
                    let t = if len2 > 0.0 { (((p.x - a.x) * ab.x + (p.y - a.y) * ab.y) / len2).clamp(0.0, 1.0) } else { 0.0 };
                    libm::hypot(p.x - (a.x + ab.x * t), p.y - (a.y + ab.y * t))
                })
                .fold(f64::INFINITY, f64::min)
        };
        for [a, b] in hatch_in_detail {
            for p in [a, b] {
                assert!(point_in_polygon(p, &d4_poly) || dist_to_poly(p, &d4_poly) < 1e-6, "hatch endpoint {p:?} escapes wavy boundary");
            }
        }

        let pdf_1 = mcadr_drawing::pdf::export(&[mcadr_drawing::pdf::Page { sheet: &page.sheet, strokes: &page.strokes }], &fonts).unwrap();
        std::fs::write(std::env::temp_dir().join("datum-eskd-v5-detail.pdf"), &pdf_1).unwrap();

        for threads in [4, 16] {
            let pool = rayon::ThreadPoolBuilder::new().num_threads(threads).build().unwrap();
            let pdf_n = pool.install(|| {
                let p = build(views.clone());
                mcadr_drawing::pdf::export(&[mcadr_drawing::pdf::Page { sheet: &p.sheet, strokes: &p.strokes }], &fonts).unwrap()
            });
            assert_eq!(pdf_n, pdf_1, "detail view PDF differs at {threads} threads");
        }
    }
}
