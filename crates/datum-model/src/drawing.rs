//! Drawing sheet resolution from a document graph, library standard templates and project
//! properties (D378, D379).

use std::collections::BTreeMap;
use std::path::Path;

#[cfg(test)]
use datum_brep::orthographic_views;
use datum_brep::{Body, TopoId, orthographic_projections};
use datum_drawing::dimension::{DimensionTextClearance, LinearDimension, LinearDirection, break_centerline, extension_overrun_mm, text_gap_mm};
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
use dimensions::{DimensionGeometry, DimensionView, DrawingDimension, METADATA_KEY};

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
        let dimensions: Vec<DrawingDimension> = node
            .metadata
            .get(METADATA_KEY)
            .map(|value| serde_json::from_value(value.clone()).map_err(|e| format!("sheet `{}`: {e}", node.name)))
            .transpose()?
            .unwrap_or_default();
        let mut page = DrawingPage {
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
                    layout_flat(flat, area, template, fonts, &dimensions, &mut page)
                }
                (_, value) => {
                    let body =
                        value.body().ok_or_else(|| format!("sheet `{}`: input `{}` must be a body or enabled unfold", node.name, source.name))?;
                    layout_body(body, area, template, fonts, &mut page)
                }
            };
            result.map_err(|e| format!("sheet `{}`: {e}", node.name))?;
        }
        if !page.dimension_views.contains_key(&DimensionView::Flat) {
            layout_dimensions(&mut page, &dimensions, fonts)?;
        }
        page.sources.resize(page.strokes.len(), None);
        out.push(page);
    }
    Ok(out)
}

fn layout_dimensions(page: &mut DrawingPage, dimensions: &[DrawingDimension], fonts: &FontStore) -> Result<(), String> {
    for dimension in dimensions {
        let label = if let Some(geometry) = page.dimension_views.get(&dimension.view) {
            let face = fonts.resolve_style(geometry.text_style()).map_err(|e| e.to_string())?;
            geometry.layout(dimension, face, &mut page.strokes)
        } else {
            None
        };
        if let Some(label) = label {
            page.sheet.texts.push(label);
        } else {
            page.unresolved_dimensions.push(dimension.placement);
        }
    }
    Ok(())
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
    for (((view, projection), [x, y]), min) in
        [DimensionView::Front, DimensionView::Top, DimensionView::Left].into_iter().zip(views).zip(origins).zip(minima)
    {
        let point = |p: Vec2| [x + (p.x - min.x) / scale, y + (p.y - min.y) / scale];
        page.dimension_views.insert(view, DimensionGeometry::orthographic(&projection, [x, y], min, scale, template, style.clone()));
        page.strokes.extend(projection.lines.into_iter().map(|[a, b]| Stroke {
            geometry: Geometry::Line { from: point(a), to: point(b) },
            width_mm: template.strokes_mm.thick,
            dash_mm: &[],
            dash_phase_mm: 0.0,
            round_caps: true,
        }));
    }
    let text = scale_label(scale);
    let face = fonts.resolve_style(&style).map_err(|e| e.to_string())?;
    let width_mm = face.measure_width_mm(&text, style.height_mm, style.width_factor);
    page.sheet.texts.push(PlacedText { text, anchor: [x + (w - width_mm) / 2.0, y], width_mm, style, align: Align::Center, compressed: false });
    Ok(())
}

fn layout_flat(
    flat: &Flat,
    area: SheetRect,
    template: &StandardTemplate,
    fonts: &FontStore,
    dimensions: &[DrawingDimension],
    page: &mut DrawingPage,
) -> Result<(), String> {
    let DrawingPage { sheet, strokes, sources, dimension_views, .. } = page;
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
    for (index, piece) in flat.pieces.iter().enumerate() {
        flat_strokes(piece, point, scale, template.strokes_mm.thick, &[], strokes);
        sources.resize(strokes.len(), flat.ids.get(index).copied());
    }
    let bend_start = strokes.len();
    let mut used = [false; BEND_STYLES.len()];
    let mut bend_dash = |direction| {
        let index = usize::from(direction == BendDirection::Down);
        used[index] = true;
        BEND_STYLES[index].1
    };
    for center in &flat.bend_centers {
        let [from, to] = center.ends.map(point);
        strokes.push(Stroke {
            geometry: Geometry::Line { from, to },
            width_mm: template.strokes_mm.thin,
            dash_mm: bend_dash(center.direction),
            dash_phase_mm: 0.0,
            round_caps: false,
        });
        sources.push(Some(center.face));
    }
    for (index, (piece, &direction)) in flat.bend_curves.iter().zip(&flat.bend_curve_directions).enumerate() {
        flat_strokes(piece, point, scale, template.strokes_mm.thin, bend_dash(direction), strokes);
        sources.resize(strokes.len(), flat.bend_curve_id(index));
    }
    let bend_range = bend_start..strokes.len();
    let style = view_text_style(template);
    let face = fonts.resolve_style(&style).map_err(|e| e.to_string())?;
    let [left, right, bottom, top] = dimension_anchors(&flat.pieces).ok_or("unfold has no outline")?.map(point);
    let dimension_start = sheet.texts.len();
    for dimension in [
        LinearDimension { anchors: [left, right], direction: LinearDirection::Horizontal, placement: [x, y + h + offset], nominal_mm: flat.size.x },
        LinearDimension { anchors: [bottom, top], direction: LinearDirection::Vertical, placement: [x + w + offset, y], nominal_mm: flat.size.y },
    ] {
        sheet.texts.extend(dimension.layout(template.dimensions, template.strokes_mm.thin, &style, face, strokes));
    }
    dimension_views.insert(DimensionView::Flat, DimensionGeometry::flat(flat, [x, y], scale, template, style.clone()));
    layout_dimensions(page, dimensions, fonts)?;

    let DrawingPage { sheet, strokes, sources, .. } = page;
    let clearances: Vec<_> = sheet.texts[dimension_start..].iter().filter_map(|label| DimensionTextClearance::new(label, face)).collect();
    let mut bend_strokes = Vec::with_capacity(bend_range.len());
    let mut bend_sources = Vec::with_capacity(bend_range.len());
    for (&stroke, &source) in strokes[bend_range.clone()].iter().zip(&sources[bend_range.clone()]) {
        break_centerline(stroke, &clearances, |fragment| {
            bend_strokes.push(fragment);
            bend_sources.push(source);
        });
    }
    strokes.splice(bend_range.clone(), bend_strokes);
    sources.splice(bend_range, bend_sources);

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
        layouts.extend(layout_graph_sheets(graph.borrow(), evaluation.borrow(), project, &BTreeMap::new(), &fonts)?);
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
