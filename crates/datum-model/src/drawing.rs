//! Drawing sheet resolution from a document graph, library standard templates and project
//! properties (D378, D379).

use std::collections::BTreeMap;
use std::path::Path;

#[cfg(test)]
use datum_brep::orthographic_views;
use datum_brep::{Body, TopoId, orthographic_projections};
use datum_drawing::dimension::{
    AngularLine, ArcLengthLine, ArrowClearance, DimensionLayout, LinearDimension, LinearDirection, RadiusLine, break_around_arrows, break_centerline,
    extension_overrun_mm, text_gap_mm,
};
use datum_drawing::font::{FontStore, TextStyle};
use datum_drawing::pdf::{Geometry, Stroke};
use datum_drawing::sheet::{
    Align, Orientation, PlacedText, SheetLayout, SheetRect, SheetSpec, StandardTemplate, layout_sheet, merge_properties, view_area,
};
use datum_graph::{Evaluation, Graph};
use datum_math::Vec2;
use datum_math::expr::{ExprError, parameter_values};
use datum_ops::{BendDirection, DrawingOrientation, Flat, FlatPiece, Op, Value as Feature};
use serde_json::Value;

use crate::{library, workspace};

pub mod dimensions;
use dimensions::{DimensionGeometry, DimensionView, DrawingAnnotation, DrawingDimension, METADATA_KEY, chain_ends, stagger_sides};

/// Loads a drawing standard template by `name` (e.g. `"ESKD"`) from the `library/drawing` cascade
/// (project → program → built-in).
pub fn load_standard(name: &str, project: Option<&Path>) -> Result<StandardTemplate, String> {
    let lib = library::load("drawing", project);
    let entry = lib.one(name)?;
    let tpl: StandardTemplate = serde_json::from_value(entry.element.clone()).map_err(|e| format!("drawing standard `{name}`: {e}"))?;
    tpl.validate().map_err(|e| format!("drawing standard `{name}`: {e}"))?;
    Ok(tpl)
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

/// A sheet and the vector primitives of its optional drawing views.
pub struct DrawingPage {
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
}

#[derive(Default)]
struct DimensionLayers {
    dimensions: Vec<PlacedDimension>,
    contours: Vec<(Stroke<'static>, Option<TopoId>)>,
    contour_views: Vec<(DimensionView, std::ops::Range<usize>)>,
    masked_lines: Vec<(Stroke<'static>, Option<TopoId>)>,
    legend: std::ops::Range<usize>,
    texts_at: usize,
    blocked: Vec<[f64; 2]>,
}

struct PlacedDimension {
    view: DimensionView,
    placement: [f64; 2],
    geometry: PlacedGeometry,
}

enum PlacedGeometry {
    Linear(LinearDimension, [Option<[[f64; 2]; 2]>; 2]),
    Angular(AngularLine),
    ArcLength(ArcLengthLine),
    Radius(RadiusLine),
}

#[derive(Default)]
pub struct DimensionOverlay {
    strokes: Vec<Stroke<'static>>,
    texts: Vec<PlacedText>,
    contour: Vec<Stroke<'static>>,
    contour_sources: Vec<Option<TopoId>>,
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
    fn resolve_annotation(&self, dimension: &DrawingAnnotation) -> Option<PlacedDimension> {
        let view = dimension.view();
        let anchors = self.dimension_views.get(&view)?;
        let geometry = match dimension {
            DrawingAnnotation::Linear(dimension) => PlacedGeometry::Linear(anchors.resolve(dimension)?, anchors.corner_guides(dimension)),
            DrawingAnnotation::Angular(dimension) => PlacedGeometry::Angular(anchors.resolve_angle(dimension)?),
            DrawingAnnotation::ArcLength(dimension) => PlacedGeometry::ArcLength(anchors.resolve_arc_length(dimension)?),
            DrawingAnnotation::Radius(dimension) => PlacedGeometry::Radius(anchors.resolve_radius(dimension)?),
        };
        Some(PlacedDimension { view, placement: dimension.placement(), geometry })
    }

    pub(crate) fn dimension_resolves(&self, dimension: &DrawingAnnotation) -> bool {
        self.resolve_annotation(dimension).is_some()
    }

    fn layout_dimension_layers(&self, extra: Option<PlacedDimension>, fonts: &FontStore) -> Result<DimensionOverlay, String> {
        let layers = &self.dimensions;
        let mut overlay = DimensionOverlay::default();
        let Some(geometry) = self.dimension_views.values().next() else { return Ok(overlay) };
        let face = fonts.resolve_style(geometry.text_style()).map_err(|e| e.to_string())?;
        let dimensions = layers.dimensions.iter().chain(extra.iter());
        let lines: Vec<_> = dimensions
            .clone()
            .enumerate()
            .filter_map(|(index, placed)| match &placed.geometry {
                PlacedGeometry::Linear(dimension, _) => Some((index, (placed.view, dimension.line()?))),
                PlacedGeometry::Angular(_) | PlacedGeometry::ArcLength(_) | PlacedGeometry::Radius(_) => None,
            })
            .collect();
        let (indices, lines): (Vec<_>, Vec<_>) = lines.into_iter().unzip();
        let marks = chain_ends(&lines, geometry.arrow_length_mm());
        let sides = stagger_sides(&lines, geometry.text_style().height_mm);
        let mut linear_layouts = indices.into_iter().zip(lines.into_iter().zip(marks).zip(sides)).peekable();
        let mut arrow_masks: BTreeMap<_, Vec<ArrowClearance>> = BTreeMap::new();
        let mut radii: BTreeMap<_, Vec<&RadiusLine>> = BTreeMap::new();
        let mut strokes = Vec::new();
        let mut numbers = Vec::with_capacity(layers.dimensions.len() + usize::from(extra.is_some()));
        for (index, placed) in dimensions.enumerate() {
            let start = strokes.len();
            let (layout, side, guide_count) = match &placed.geometry {
                PlacedGeometry::Linear(dimension, guides) => {
                    let Some((_, (((_, line), ends), side))) = linear_layouts.next_if(|(line_index, _)| *line_index == index) else { continue };
                    geometry.layout_corner_guides(dimension, *guides, &mut strokes);
                    let guide_count = strokes.len() - start;
                    (geometry.layout_lines(&line, ends, face, &mut strokes), side, guide_count)
                }
                PlacedGeometry::Angular(line) => (geometry.layout_angle(line, face, &mut strokes), 0.0, 0),
                PlacedGeometry::ArcLength(line) => (geometry.layout_arc_length(line, face, &mut strokes), 0.0, 0),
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
                    (geometry.layout_radius(line, face, &mut strokes), 0.0, 0)
                }
            };
            let DimensionLayout { number, extension_lines, arrows } = layout;
            arrow_masks.entry(placed.view).or_default().extend(arrows.into_iter().flatten());
            numbers.push((
                number.with_stagger(side),
                placed.placement,
                index == layers.dimensions.len(),
                placed.view,
                start..strokes.len(),
                guide_count + extension_lines,
            ));
        }

        let arrows = |view| arrow_masks.get(&view).map_or(&[][..], Vec::as_slice);
        let mut spans = Vec::new();
        for (view, range) in &layers.contour_views {
            for &(stroke, source) in &layers.contours[range.clone()] {
                break_around_arrows(stroke, arrows(*view), &mut spans, |fragment| {
                    overlay.contour.push(fragment);
                    overlay.contour_sources.push(source);
                });
            }
        }
        for (_, _, preview, view, range, extensions) in &numbers {
            let start = overlay.strokes.len();
            let (extensions, marks) = strokes[range.clone()].split_at(*extensions);
            for &stroke in extensions {
                break_around_arrows(stroke, arrows(*view), &mut spans, |fragment| overlay.strokes.push(fragment));
            }
            overlay.strokes.extend_from_slice(marks);
            if *preview {
                overlay.preview_strokes = start..overlay.strokes.len();
            }
        }
        let mut masks = Vec::with_capacity(numbers.len());
        for (number, placement, preview, ..) in numbers {
            let shelf = overlay.strokes.len();
            if let Some(label) = number.place(face, geometry.width_mm(), self.sheet.frame, &overlay.contour, &mut overlay.strokes, &mut masks) {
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
        for placed in self.dimensions.dimensions.iter().filter(|placed| placed.view == dimension.view) {
            let PlacedGeometry::Linear(neighbor, _) = &placed.geometry else { continue };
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
        let measured = snapped.unwrap_or(resolved);
        let placement = measured.placement;
        let extra =
            PlacedDimension { view: dimension.view, placement, geometry: PlacedGeometry::Linear(measured, geometry.corner_guides(dimension)) };
        let mut overlay = self.layout_dimension_layers(Some(extra), fonts).ok()?;
        overlay.placement = Some(placement);
        Some(overlay)
    }

    pub fn preview_annotation(&self, dimension: &DrawingAnnotation, fonts: &FontStore) -> Option<DimensionOverlay> {
        if let DrawingAnnotation::Linear(dimension) = dimension {
            return self.preview_dimension(dimension, fonts);
        }
        let extra = self.resolve_annotation(dimension)?;
        let mut overlay = self.layout_dimension_layers(Some(extra), fonts).ok()?;
        overlay.placement = Some(dimension.placement());
        Some(overlay)
    }

    pub fn preview_strokes<'a>(&'a self, preview: &'a DimensionOverlay) -> impl Iterator<Item = (Stroke<'static>, Option<TopoId>, bool)> + 'a {
        let layers = &self.dimensions;
        let legend = layers.legend.clone();
        preview
            .contour
            .iter()
            .copied()
            .zip(preview.contour_sources.iter().copied())
            .chain(preview.masked_lines.iter().copied())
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
    let proj_props = project_properties(project)?;
    let values = parameter_values(graph.parameters());
    let lookup = |name: &str| values.get(name).cloned().unwrap_or_else(|| Err(ExprError::Unknown(name.into())));
    let mut sheet_nodes = Vec::new();
    for node in graph.nodes().iter().filter(|node| matches!(node.op, Op::DrawingSheet { .. })) {
        if node.enabled.resolve(&lookup).map_err(|e| format!("sheet `{}` enabled: {e}", node.name))? != 0.0 {
            sheet_nodes.push(node);
        }
    }

    let total = sheet_nodes.len();
    let mut templates: BTreeMap<String, StandardTemplate> = BTreeMap::new();
    let mut out = Vec::with_capacity(total);
    let mut cursor_x = 0.0;

    for (idx, node) in sheet_nodes.iter().enumerate() {
        let Op::DrawingSheet { standard, format, orientation, title_block, gap_mm, properties } = &node.op else {
            continue;
        };
        if !templates.contains_key(standard) {
            let loaded = load_standard(standard, project)?;
            templates.insert(standard.clone(), loaded);
        }
        let Some(template) = templates.get(standard) else {
            return Err(format!("drawing standard `{standard}` not loaded"));
        };
        let auto_props = BTreeMap::from([("sheet".to_string(), (idx + 1).to_string()), ("sheets".to_string(), total.to_string())]);
        let merged = merge_properties(&[&proj_props, doc_props, &auto_props]);
        let spec = SheetSpec {
            format: format.clone(),
            orientation: orientation.map(|o| match o {
                DrawingOrientation::Portrait => Orientation::Portrait,
                DrawingOrientation::Landscape => Orientation::Landscape,
            }),
            title_block: title_block.clone(),
            gap_mm: *gap_mm,
            properties: properties.clone(),
        };
        let laid = layout_sheet(template, &spec, &merged, fonts, cursor_x).map_err(|e| format!("sheet `{}`: {e}", node.name))?;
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
        let mut page = DrawingPage {
            dimensions: DimensionLayers::default(),
            name: node.name.clone(),
            sheet: laid,
            strokes: Vec::new(),
            unfold: None,
            sources: Vec::new(),
            dimension_views: BTreeMap::new(),
            unresolved_dimensions: Vec::new(),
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
        if let Some(ix) = drawing_source {
            let source = &graph.nodes()[ix as usize];
            let value = evaluation.results[ix as usize].as_ref().map_err(|e| format!("sheet `{}`, source `{}`: {e}", node.name, source.name))?;
            let area = view_area(template, &spec, page.sheet.frame);
            let result = match (&source.op, value.as_ref()) {
                (Op::Unfold { .. }, Feature::Flat(flat)) => {
                    page.unfold = source.inputs.first().map(|&body| (source.name.clone(), graph.nodes()[body as usize].name.clone()));
                    layout_flat(flat, area, template, fonts, &mut page)
                }
                (_, value) => {
                    let body =
                        value.body().ok_or_else(|| format!("sheet `{}`: input `{}` must be a body or enabled unfold", node.name, source.name))?;
                    layout_body(body, area, template, fonts, &mut page)
                }
            };
            result.map_err(|e| format!("sheet `{}`: {e}", node.name))?;
        }
        for dimension in &dimensions {
            if let Some(resolved) = page.resolve_annotation(dimension) {
                page.dimensions.dimensions.push(resolved);
            } else {
                page.unresolved_dimensions.push(dimension.placement());
            }
        }
        page.dimensions.texts_at = page.sheet.texts.len();
        let DimensionOverlay { strokes, texts, contour, contour_sources, masked_lines, blocked, .. } = page.layout_dimension_layers(None, fonts)?;
        let legend = std::mem::take(&mut page.strokes);
        page.strokes = contour;
        page.sources = contour_sources;
        for (stroke, source) in masked_lines {
            page.strokes.push(stroke);
            page.sources.push(source);
        }
        let legend_start = page.strokes.len();
        page.strokes.extend(legend);
        page.dimensions.legend = legend_start..page.strokes.len();
        page.strokes.extend(strokes);
        page.sheet.append_texts(texts);
        page.sources.resize(page.strokes.len(), None);
        page.dimensions.blocked = blocked;
        out.push(page);
    }
    Ok(out)
}

// Reduction scales from GOST 2.302-68, in order of preference for a plotted blank.
const SCALE_DENOMINATORS: [f64; 14] = [1.0, 2.0, 2.5, 4.0, 5.0, 10.0, 15.0, 20.0, 25.0, 40.0, 50.0, 75.0, 100.0, 200.0];
const BEND_STYLES: [(BendDirection, &[f64], &str); 2] =
    [(BendDirection::Up, &[3.0, 0.8, 0.55, 0.8], "Гиб вверх"), (BendDirection::Down, &[1.1, 0.7], "Гиб вниз")];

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
    format!("1:{}", scale.to_string().replace('.', ","))
}

fn layout_body(body: &Body, area: SheetRect, template: &StandardTemplate, fonts: &FontStore, page: &mut DrawingPage) -> Result<(), String> {
    let (lo, hi) = body.bounds();
    let size = hi - lo;
    let style = view_text_style(template);
    let margin = 2.0 * style.height_mm;
    let gap = 3.0 * style.height_mm;
    let text = 2.0 * style.height_mm;
    let scale = SCALE_DENOMINATORS
        .into_iter()
        .find(|&d| (size.x + size.y) / d + gap + 2.0 * margin <= area.w && (size.z + size.y) / d + gap + text + 2.0 * margin <= area.h)
        .ok_or("orthographic views do not fit in the drawing frame at the supported scales")?;
    let w = (size.x + size.y) / scale + gap;
    let h = (size.z + size.y) / scale + gap + text;
    let x = area.x + (area.w - w) / 2.0;
    let y = area.y + (area.h - h) / 2.0;
    let upper = y + text + size.y / scale + gap;

    // First-angle projection: top below the front, left to its right.
    let origins = [[x, upper], [x, y + text], [x + size.x / scale + gap, upper]];
    let minima = [Vec2::new(lo.x, lo.z), Vec2::new(lo.x, lo.y), Vec2::new(-hi.y, lo.z)];
    let views = orthographic_projections(body).map_err(|e| e.to_string())?;
    for (((view, mut projection), [x, y]), min) in
        [DimensionView::Front, DimensionView::Top, DimensionView::Left].into_iter().zip(views).zip(origins).zip(minima)
    {
        let point = |p: Vec2| [x + (p.x - min.x) / scale, y + (p.y - min.y) / scale];
        page.dimension_views.insert(view, DimensionGeometry::orthographic(&mut projection, [x, y], min, scale, template, style.clone()));
        page.dimensions.masked_lines.extend(
            circle_centerlines(projection.circles.into_iter().map(|(center, radius)| (point(center), radius / scale)), template.strokes_mm.thin)
                .map(|stroke| (stroke, None)),
        );
        let start = page.dimensions.contours.len();
        page.dimensions.contours.extend(projection.lines.into_iter().map(|[a, b]| {
            (
                Stroke {
                    geometry: Geometry::Line { from: point(a), to: point(b) },
                    width_mm: template.strokes_mm.thick,
                    dash_mm: &[],
                    dash_phase_mm: 0.0,
                    round_caps: true,
                },
                None,
            )
        }));
        page.dimensions.contour_views.push((view, start..page.dimensions.contours.len()));
    }
    let text = scale_label(scale);
    let face = fonts.resolve_style(&style).map_err(|e| e.to_string())?;
    let width_mm = face.measure_width_mm(&text, style.height_mm, style.width_factor);
    page.sheet.texts.push(PlacedText { text, anchor: [x + (w - width_mm) / 2.0, y], width_mm, style, align: Align::Center, compressed: false });
    Ok(())
}

fn layout_flat(flat: &Flat, area: SheetRect, template: &StandardTemplate, fonts: &FontStore, page: &mut DrawingPage) -> Result<(), String> {
    let DrawingPage { sheet, strokes, dimension_views, dimensions, .. } = page;
    // GOST 2.307-2011, 5.10 and 5.11: extension overrun and contour-to-dimension clearance.
    let text_height = template.text.height_mm;
    let offset = (2.0 * text_height).max(10.0);
    let overrun = extension_overrun_mm(text_height);
    let text_gap = text_gap_mm(text_height);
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
    let point = |p: Vec2| [x + p.x / scale, y + p.y / scale];
    let mut piece_strokes = Vec::new();
    for (index, piece) in flat.pieces.iter().enumerate() {
        flat_strokes(piece, point, scale, template.strokes_mm.thick, &[], &mut piece_strokes);
        dimensions.contours.extend(piece_strokes.drain(..).map(|stroke| (stroke, flat.ids.get(index).copied())));
    }
    let circles = flat.pieces.iter().filter_map(|piece| match piece {
        FlatPiece::Circle { center, radius } => Some((point(*center), radius / scale)),
        _ => None,
    });
    dimensions.masked_lines.extend(circle_centerlines(circles, template.strokes_mm.thin).map(|stroke| (stroke, None)));
    dimensions.contour_views.push((DimensionView::Flat, 0..dimensions.contours.len()));
    let mut used = [false; 2];
    let mut bend_dash = |direction| {
        let index = usize::from(direction == BendDirection::Down);
        used[index] = true;
        BEND_STYLES[index].1
    };
    for center in &flat.bend_centers {
        dimensions.masked_lines.push((
            Stroke {
                geometry: Geometry::Line { from: point(center.ends[0]), to: point(center.ends[1]) },
                width_mm: template.strokes_mm.thin,
                dash_mm: bend_dash(center.direction),
                dash_phase_mm: 0.0,
                round_caps: false,
            },
            Some(center.face),
        ));
    }
    for (index, (piece, &direction)) in flat.bend_curves.iter().zip(&flat.bend_curve_directions).enumerate() {
        flat_strokes(piece, point, scale, template.strokes_mm.thin, bend_dash(direction), &mut piece_strokes);
        dimensions.masked_lines.extend(piece_strokes.drain(..).map(|stroke| (stroke, flat.bend_curve_id(index))));
    }
    let style = view_text_style(template);
    let face = fonts.resolve_style(&style).map_err(|e| e.to_string())?;
    let [left, right, bottom, top] = dimension_anchors(&flat.pieces).ok_or("unfold has no outline")?.map(point);
    dimensions.dimensions.extend(
        [
            LinearDimension {
                anchors: [left, right],
                direction: LinearDirection::Horizontal,
                placement: [x, y + h + offset],
                nominal_mm: flat.size.x,
            },
            LinearDimension { anchors: [bottom, top], direction: LinearDirection::Vertical, placement: [x + w + offset, y], nominal_mm: flat.size.y },
        ]
        .map(|dimension| PlacedDimension {
            view: DimensionView::Flat,
            placement: dimension.placement,
            geometry: PlacedGeometry::Linear(dimension, [None; 2]),
        }),
    );
    dimension_views.insert(DimensionView::Flat, DimensionGeometry::flat(flat, [x, y], scale, template, style.clone()));

    let mut labels = Vec::new();
    let mut label = |text: String, x: f64, y: f64| {
        let width_mm = face.measure_width_mm(&text, style.height_mm, style.width_factor);
        labels.push(PlacedText { text, anchor: [x - width_mm / 2.0, y], width_mm, style: style.clone(), align: Align::Center, compressed: false });
    };
    label(scale_label(scale), x + w / 2.0, y - 2.0 * text_height);
    let legend_y = y - 4.0 * style.height_mm;
    let sample_length = 18.0;
    let gap = style.height_mm;
    let legend = BEND_STYLES
        .iter()
        .zip(used)
        .filter(|(_, used)| *used)
        .map(|(&(_, dash, text), _)| (dash, text, face.measure_width_mm(text, style.height_mm, style.width_factor)));
    let legend_width = legend.clone().map(|(_, _, width)| sample_length + 2.0 * gap + width).sum::<f64>() - gap;
    let mut left = x + (w - legend_width) / 2.0;
    for (dash, text, width) in legend {
        let line_y = legend_y + style.height_mm / 2.0;
        strokes.push(Stroke {
            geometry: Geometry::Line { from: [left, line_y], to: [left + sample_length, line_y] },
            width_mm: template.strokes_mm.thin,
            dash_mm: dash,
            dash_phase_mm: 0.0,
            round_caps: false,
        });
        label(text.to_owned(), left + sample_length + gap + width / 2.0, legend_y);
        left += sample_length + 2.0 * gap + width;
    }
    sheet.append_texts(labels);
    Ok(())
}

fn circle_centerlines(circles: impl Iterator<Item = ([f64; 2], f64)>, width_mm: f64) -> impl Iterator<Item = Stroke<'static>> {
    const DASH: [f64; 4] = [5.0, 1.0, 1.0, 1.0];
    const PERIOD: f64 = DASH[0] + DASH[1] + DASH[2] + DASH[3];
    const MID_DASH: f64 = DASH[0] / 2.0;

    let mut outer_radii = BTreeMap::<_, f64>::new();
    for (center, radius) in circles {
        let key = center.map(|coordinate| (coordinate + 0.0).to_bits());
        let outer = outer_radii.entry(key).or_insert(radius);
        *outer = outer.max(radius);
    }

    outer_radii.into_iter().flat_map(move |(center, radius)| {
        let [x, y] = center.map(f64::from_bits);
        let mut end = radius + 2.0;
        // GOST 2.303-68: small circles use solid centre lines. For larger circles the
        // two long dashes cross at the centre and both ends terminate in ink.
        let (dash_mm, dash_phase_mm): (&[f64], f64) = if radius < 6.0 {
            (&[], 0.0)
        } else {
            let at_end = (MID_DASH + end).rem_euclid(PERIOD);
            let short_end = DASH[0] + DASH[1] + DASH[2];
            if at_end >= short_end {
                end -= at_end - short_end;
            } else if (DASH[0]..=DASH[0] + DASH[1]).contains(&at_end) {
                end -= at_end - DASH[0];
            }
            (&DASH, (MID_DASH - end).rem_euclid(PERIOD))
        };
        [Geometry::Line { from: [x - end, y], to: [x + end, y] }, Geometry::Line { from: [x, y - end], to: [x, y + end] }].map(|geometry| Stroke {
            geometry,
            width_mm,
            dash_mm,
            dash_phase_mm,
            round_caps: false,
        })
    })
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
    width_mm: f64,
    dash_mm: &'static [f64],
    out: &mut Vec<Stroke<'static>>,
) {
    use std::f64::consts::TAU;

    let mut push = |geometry| out.push(Stroke { geometry, width_mm, dash_mm, dash_phase_mm: 0.0, round_caps: dash_mm.is_empty() });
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

pub(crate) fn document_pages(graph: &Graph, evaluation: &Evaluation, project: Option<&Path>) -> Result<(Vec<DrawingPage>, FontStore), String> {
    let fonts = FontStore::load_dirs(&workspace::font_dirs(project)?).map_err(|e| e.to_string())?;
    let pages = layout_graph_sheets(graph, evaluation, project, &BTreeMap::new(), &fonts)?;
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
    let fonts = FontStore::load_dirs(&workspace::font_dirs(project)?).map_err(|e| e.to_string())?;
    let mut layouts = Vec::new();
    for row in rows {
        let (graph, evaluation) = row?;
        let pages = layout_graph_sheets(graph.borrow(), evaluation.borrow(), project, &BTreeMap::new(), &fonts)?;
        if let Some(page) = pages.iter().find(|page| !page.blocked_dimensions().is_empty()) {
            return Err(format!("sheet `{}`: no clearance for {} dimension number(s)", page.name, page.blocked_dimensions().len()));
        }
        layouts.extend(pages);
    }
    let sheets: Vec<_> = layouts.iter().map(|page| datum_drawing::pdf::Page { sheet: &page.sheet, strokes: &page.strokes }).collect();
    let bytes = datum_drawing::pdf::export(&sheets, &fonts)?;
    std::fs::write(path, bytes).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(sheets.len())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::path::PathBuf;

    use datum_graph::Evaluator;

    use super::*;

    fn repo_fonts() -> FontStore {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap().to_path_buf();
        FontStore::load_dirs(&[root.join("fonts")]).unwrap()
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
        let pdf = || datum_drawing::pdf::export(&[datum_drawing::pdf::Page { sheet: &page.sheet, strokes: &page.strokes }], &fonts).unwrap();
        assert_eq!(pdf(), pdf());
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
        let as_pdf = |strokes| datum_drawing::pdf::export(&[datum_drawing::pdf::Page { sheet: &page.sheet, strokes }], &fonts).unwrap();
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

        let level = top + 35.0;
        let short = dimension(0.0, 1.5, level);
        let wide = dimension(3.0, 40.0, level + 8.0);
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
        let top = targets.iter().map(|entry| entry.2[0][1]).max_by(f64::total_cmp).unwrap();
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
            placement: [0.0, top + height],
        };
        let set = |graph: &mut Graph, dimensions: &[DrawingDimension]| {
            let metadata = BTreeMap::from([(METADATA_KEY.to_owned(), serde_json::to_value(dimensions).unwrap())]);
            graph.set_metadata(graph.find("drawing").unwrap(), metadata);
        };
        // Insertion order differs from the order across the lines.
        let upper = dimension(0.0, 50.0);
        let lower = dimension(20.0, 34.0);
        let isolated = dimension(0.0, 65.0);
        let middle = dimension(10.0, 42.0);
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
        let pdf = |strokes| datum_drawing::pdf::export(&[datum_drawing::pdf::Page { sheet: &page.sheet, strokes }], &fonts).unwrap();
        assert_eq!(pdf(&preview_strokes), pdf(&page.strokes));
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
        let flat = datum_ops::unfold_side(body, false, 0.5).unwrap();
        let template = load_standard("ESKD", None).unwrap();
        let geometry = DimensionGeometry::flat(&flat, [10.0, 15.0], 2.0, &template, view_text_style(&template));
        let targets: Vec<_> = geometry.targets(LinearDirection::Horizontal).collect();
        let (id, _, [point, _]) = targets.iter().find(|(_, kind, _)| *kind == AnchorKind::RoundedCorner).copied().unwrap();
        let (other, kind, _) = targets.iter().find(|(_, kind, [p, _])| *kind == AnchorKind::Start && p[0] != point[0]).copied().unwrap();
        let dimension = DrawingDimension {
            view: DimensionView::Flat,
            anchors: [Anchor { id: format!("{id:?}"), kind: AnchorKind::RoundedCorner }, Anchor { id: format!("{other:?}"), kind }],
            direction: LinearDirection::Horizontal,
            placement: [10.0, 40.0],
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
        };
        let initial = geometry.resolve(&dimension).unwrap();
        assert_eq!(initial.nominal_mm, 2.0);
        let preview = page.preview_dimension(&dimension, &fonts).unwrap();
        let preview_strokes: Vec<_> = page.preview_strokes(&preview).map(|(stroke, _, _)| stroke).collect();
        graph.set_metadata(graph.find("drawing").unwrap(), BTreeMap::from([(METADATA_KEY.to_owned(), json!([dimension]))]));
        let placed = pages(&graph);
        let page = &placed[0];
        let pdf = |strokes| datum_drawing::pdf::export(&[datum_drawing::pdf::Page { sheet: &page.sheet, strokes }], &fonts).unwrap();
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
        let preview_pdf = datum_drawing::pdf::export(&[datum_drawing::pdf::Page { sheet: &page.sheet, strokes: &strokes }], &fonts).unwrap();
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
        use datum_drawing::dimension::RadiusStyle;
        use dimensions::RadiusDimension;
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
        let mut dimension = RadiusDimension { view, arc: format!("{id:?}"), fraction: 0.73, placement: [0.0; 2], line_style: RadiusStyle::Short };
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
            let pdf = |strokes| datum_drawing::pdf::export(&[datum_drawing::pdf::Page { sheet: &saved.sheet, strokes }], &fonts).unwrap();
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
        use datum_drawing::dimension::RadiusStyle;
        use dimensions::RadiusDimension;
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
        let mut radius = RadiusDimension { view, arc: format!("{id:?}"), fraction: 0.73, placement: [0.0; 2], line_style: RadiusStyle::Center };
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
            let preview_pdf = datum_drawing::pdf::export(&[datum_drawing::pdf::Page { sheet: &preview_sheet, strokes: &strokes }], &fonts).unwrap();
            let saved_pdf = datum_drawing::pdf::export(&[datum_drawing::pdf::Page { sheet: &saved.sheet, strokes: &saved.strokes }], &fonts).unwrap();
            assert!(preview_pdf == saved_pdf);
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
        let pdf = |strokes| datum_drawing::pdf::export(&[datum_drawing::pdf::Page { sheet: &page.sheet, strokes }], &fonts).unwrap();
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
        };
        let original = top.resolve(&dimension).unwrap();
        assert!(original.nominal_mm > 0.0 && original.nominal_mm < 40.0);
        assert!(pages[0].dimension_views[&DimensionView::Front].resolve(&dimension).is_none());

        session.execute("add_drawing_dimension", &json!({"sheet": "drawing", "dimension": dimension})).unwrap();
        session.execute("save", &json!({})).unwrap();
        session.execute("open", &json!({"path": model_path})).unwrap();
        let (pages, _) = session.drawing_pages().unwrap();
        assert_eq!(pages[0].sheet.texts.len(), initial_texts + 1);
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
        let graph = crate::parse(include_str!("../../../tests/models/revolve_groove.json")).unwrap();
        let evaluation = Evaluator::default().evaluate(&graph);
        let body = evaluation.final_values(&graph).into_iter().find_map(|value| value.body()).unwrap();
        let [front, top, _] = orthographic_views(body).unwrap();

        for view in [front, top] {
            for sign in [-1.0, 1.0] {
                let mut groove: Vec<_> = view
                    .iter()
                    .filter_map(|&[a, b]| {
                        let mut ends = [a, b];
                        ends.sort_by(|a, b| a.x.total_cmp(&b.x));
                        (ends[0].x >= 28.0 && ends[1].x <= 40.0 && ends[0].x < ends[1].x && ends.iter().all(|p| sign * p.y > 22.0)).then_some(ends)
                    })
                    .collect();
                groove.sort_by(|a, b| a[0].x.total_cmp(&b[0].x));
                let mut previous = (28.0, 30.0 * sign);
                for [a, b] in groove {
                    assert!((a.x - previous.0).abs() < 1e-10 && (a.y - previous.1).abs() < 1e-10, "{previous:?} -> {a:?} -> {b:?}");
                    for p in [a, b] {
                        let radius_squared = (p.x - 34.0).powi(2) + (p.y - 30.0 * sign).powi(2);
                        assert!((radius_squared - 36.0).abs() < 1e-10);
                    }
                    previous = (b.x, b.y);
                }
                assert!((previous.0 - 40.0).abs() < 1e-10 && (previous.1 - 30.0 * sign).abs() < 1e-10);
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
        assert!(labels.contains(&"Гиб вверх"), "{labels:?}");
        assert!(plotted_bends.iter().all(|(stroke, _)| stroke.dash_mm == BEND_STYLES[0].1));

        let evaluated = evaluator.evaluate(&graph);
        let body = evaluated.results[2].as_ref().unwrap().body().unwrap();
        let [front, back] = [false, true].map(|back| datum_ops::unfold_side(body, back, 0.5).unwrap());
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
    fn a_drawing_distinguishes_opposite_bends_on_the_same_blank() {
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
        for (_, dash, legend) in BEND_STYLES {
            assert!(page.sheet.texts.iter().any(|text| text.text == legend));
            let plotted = page.strokes.iter().zip(&page.sources).filter(|(stroke, source)| stroke.dash_mm == dash && source.is_some()).count();
            assert_eq!(plotted, 4, "one axis per bend in direction {legend}");
        }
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
        };
        let nominal = geometry.resolve(&dimension).unwrap().nominal_mm;
        let bends: Vec<_> = geometry.targets(LinearDirection::Vertical).filter(|(_, kind, _)| *kind == AnchorKind::Bend).collect();
        let bend_dimension = DrawingDimension {
            view: DimensionView::Flat,
            anchors: [anchor(bends.first().unwrap()), anchor(bends.last().unwrap())],
            direction: LinearDirection::Vertical,
            placement: [220.0, 90.0],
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
}
