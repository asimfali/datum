//! Paper preview of the same laid-out drawing exported to PDF.

use mcadr_model::drawing::{DrawingDocument, DrawingPreview, DrawingSession, ProjectionDirection, VIEWS_KEY};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use egui::{Color32, Pos2, Rect, Stroke, Vec2};
use mcadr_brep::TopoId;
use mcadr_drawing::font::FontStore;
use mcadr_drawing::pdf::Geometry;
use mcadr_model::drawing::dimensions::{DimensionView, DrawingAnnotation, METADATA_KEY, TECHNICAL_REQUIREMENTS_KEY};
use mcadr_model::drawing::{DimensionOverlay, DrawingPage, STANDARD_KEY, SectionMarkGeometry, TABLE_KEY};
use serde::Deserialize;
use serde_json::Value;

use crate::app::OpenModels;
use crate::canvas::Canvas;

mod creation;
mod dimensions;
mod placement;
mod sketch_view;
use dimensions::DimensionTool;
pub(crate) use placement::{Control, DirectionPick};

use mcadr_drawing::sheet::{DrawingElement, LayerAssignments};
pub(crate) const SELECTED: Color32 = Color32::from_rgb(225, 106, 32);

pub type PreviewResult = Arc<Result<Preview, String>>;

#[derive(Default)]
pub struct Cache {
    values: Vec<(TopoId, Option<mcadr_graph::ValueRef>, [Option<serde_json::Value>; 4])>,
    preview: Option<PreviewResult>,
}

impl Cache {
    pub fn update(&mut self, session: &mcadr_model::Session) -> PreviewResult {
        let nodes = session.graph().nodes();
        // A linked source can depend on features and parameters outside the sheet's inputs.
        // Rebuild on worker updates, keeping the resulting preview for all UI frames.
        if nodes.iter().any(|n| matches!(n.op, mcadr_ops::Op::DrawingSheet { .. }) && n.metadata.contains_key(TABLE_KEY)) {
            self.preview = None;
            self.values.clear();
            return Arc::new(Preview::new(session));
        }
        let evaluated = &session.evaluation().results;
        let values: Vec<_> = nodes
            .iter()
            .enumerate()
            .filter(|(_, node)| matches!(node.op, mcadr_ops::Op::DrawingSheet { .. } | mcadr_ops::Op::Plane { .. }))
            .flat_map(|(index, node)| std::iter::once(index).chain(node.inputs.iter().map(|&input| input as usize)))
            .map(|index| {
                (
                    nodes[index].id,
                    evaluated[index].as_ref().ok().cloned(),
                    [METADATA_KEY, TECHNICAL_REQUIREMENTS_KEY, STANDARD_KEY, mcadr_model::drawing::VIEWS_KEY]
                        .map(|key| nodes[index].metadata.get(key)),
                )
            })
            .collect();
        if let Some(preview) = &self.preview
            && preview.is_ok()
            && values.iter().all(|(_, value, _)| value.is_some())
            && values.len() == self.values.len()
            && values.iter().zip(&self.values).all(|((id, value, metadata), (old_id, old_value, old_metadata))| {
                id == old_id
                    && metadata.iter().zip(old_metadata).all(|(new, old)| *new == old.as_ref())
                    && match (value, old_value) {
                        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                        (None, None) => true,
                        _ => false,
                    }
            })
        {
            return preview.clone();
        }
        let preview = Arc::new(Preview::new(session));
        self.values = values.into_iter().map(|(id, value, metadata)| (id, value, metadata.map(|v| v.cloned()))).collect();
        self.preview = Some(preview.clone());
        preview
    }
}

struct ViewMove {
    page: usize,
    selected: DimensionView,
    family: BTreeSet<DimensionView>,
    start: [f64; 2],
    delta: [f64; 2],
    all: bool,
    axes: BTreeSet<usize>,
}

impl ViewMove {
    fn keys(&self) -> BTreeSet<DimensionView> {
        if self.all { self.family.clone() } else { BTreeSet::from([self.selected]) }
    }
}

#[derive(Default)]
pub(crate) struct DrawingView {
    canvas: Canvas,
    selected_edge: Option<TopoId>,
    selected_view: Option<(usize, mcadr_model::drawing::dimensions::DimensionView)>,
    cap_texture: Option<egui::TextureHandle>,
    dimension: Option<DimensionTool>,
    creation: Option<creation::Command>,
    linear: Option<mcadr_drawing::dimension::LinearDirection>,
    placement: Option<placement::Tool>,
    move_drag: Option<ViewMove>,
    pub(crate) repair: Option<(String, DrawingAnnotation)>,
    /// The scale chosen for new views; `None` lets the sheet's blank pick one.
    pub(crate) scale: Option<f64>,
    /// Local sketch ID being placed on the sheet by the next click.
    fragment_place: Option<String>,
    /// Linked model sketch template being placed on the sheet by the next click.
    sketch_place: Option<mcadr_model::drawing::SketchView>,
    /// Text being edited for the selected section contour's offset.
    section_offset: Option<(String, mcadr_model::drawing::dimensions::DimensionView, u64, String)>,
    /// Text being edited for the selected section contour's designation letter.
    section_letter: Option<(String, mcadr_model::drawing::dimensions::DimensionView, Option<String>, String)>,
}

pub(crate) enum DrawingAction<'a> {
    Create(Box<mcadr_model::drawing::DrawingView>),
    Views(&'a DrawingPage, Vec<mcadr_model::drawing::DrawingView>),
    Move(&'a DrawingPage, Vec<mcadr_model::drawing::DrawingView>),
    Select(&'a DrawingPage, TopoId),
    AddDimension(&'a DrawingPage, DrawingAnnotation),
    PlaceFragment(&'a DrawingPage, [f64; 2]),
    PlaceSketchView(&'a DrawingPage, [f64; 2]),
}

pub struct Preview {
    pub pages: Vec<DrawingPage>,
    fonts: FontStore,
}

/// Independent of the active model tab and its editing tools.
pub(crate) struct Standalone {
    path: std::path::PathBuf,
    session: Option<DrawingSession>,
    pending: Option<std::sync::mpsc::Receiver<Result<LoadedDrawing, String>>>,
    loaded: Option<Result<LoadedDrawing, String>>,
    checking: Option<std::sync::mpsc::Receiver<Result<Replacement, String>>>,
    replacement: Option<Replacement>,
    error: Option<String>,
    view: DrawingView,
    selected_sheet: usize,
    rename: Option<(usize, String)>,
    standards: Option<Vec<String>>,
    tree: Option<(String, Vec<SheetRow>)>,
    orientation: Option<(usize, Option<mcadr_drawing::sheet::Orientation>)>,
    render_needed: bool,
    /// Selected local sketch ID (or the first when none chosen).
    fragment: Option<String>,
    sketch_tool: sketch_view::SketchViewTool,
    /// Model projection cache shared by every preview of this document, including undo/redo.
    preview: Arc<Mutex<DrawingPreview>>,
    pub(crate) isolation: Option<crate::app::Isolation>,
    /// Incremented whenever rendered pages are replaced, invalidating creation previews.
    pages_generation: u64,
}

struct LoadedDrawing {
    preview: Preview,
    warnings: BTreeMap<PathBuf, Vec<String>>,
    #[cfg(test)]
    projections: (usize, usize),
}

struct Replacement {
    original: Vec<u8>,
    doc: DrawingDocument,
    drawing: LoadedDrawing,
    description: String,
}

impl Replacement {
    fn prepare(path: &Path, base: &DrawingDocument, old: &Path, selected: &Path, sources: &OpenModels) -> Result<Self, String> {
        let original = std::fs::read(path).map_err(|e| e.to_string())?;
        let mut doc = base.clone();
        let base_path = path.canonicalize().map_err(|e| e.to_string())?;
        let file = selected.canonicalize().map_err(|e| e.to_string())?;
        let dir = base_path.parent().ok_or("missing drawing directory")?;
        let (depth, tail) = dir
            .ancestors()
            .enumerate()
            .find_map(|(n, root)| file.strip_prefix(root).ok().map(|p| (n, p)))
            .ok_or("expected a model on the same drive as the drawing")?;
        let mut new = PathBuf::new();
        for _ in 0..depth {
            new.push("..");
        }
        new.push(tail);
        let result = DrawingPreview::default().relink_with(&mut doc, old, &new, &|p| sources.lookup(p))?;
        let drawing = LoadedDrawing::from_result(&doc, result)?;
        Ok(Self { original, doc, drawing, description: format!("{} → {}", old.display(), new.display()) })
    }

    fn save(&self, path: &Path, session: &mut DrawingSession, changed: &str) -> Result<(), String> {
        if std::fs::read(path).map_err(|e| e.to_string())? != self.original {
            return Err(changed.into());
        }
        let doc = self.doc.clone();
        session.edit(|target| {
            *target = doc;
            Ok(())
        })?;
        session.save()
    }
}

impl LoadedDrawing {
    fn from_result(doc: &DrawingDocument, result: mcadr_model::drawing::PreviewResult) -> Result<Self, String> {
        #[cfg(test)]
        let projections = (result.computed_projections, result.reused_projections);
        let mcadr_model::drawing::PreviewResult { fonts, pages, unavailable, unavailable_sketches, .. } = result;
        let mut warnings = BTreeMap::<PathBuf, Vec<String>>::new();
        for ((sheet, view), error) in unavailable {
            let index = doc.sheets().iter().position(|s| s["name"] == sheet).ok_or("unknown sheet")?;
            let source = doc.view_source(index, view)?.ok_or("missing source")?;
            warnings.entry(source.document).or_default().push(format!("{sheet} · {view:?} — {error}"));
        }
        for ((sheet, view), error) in unavailable_sketches {
            let index = doc.sheets().iter().position(|s| s["name"] == sheet).ok_or("unknown sheet")?;
            let source = doc.sketch_views(index)?.get(view).ok_or("missing sketch view")?.document.clone();
            warnings.entry(source).or_default().push(format!("{sheet} · sketch {} — {error}", view + 1));
        }
        Ok(Self {
            preview: Preview { pages, fonts },
            warnings,
            #[cfg(test)]
            projections,
        })
    }
}

fn metadata_view_key(view: &Value) -> Option<DimensionView> {
    if let Some(key) = view.get("legacy_key") {
        return DimensionView::deserialize(key).ok();
    }
    if let Some(id) = view.get("id").and_then(Value::as_u64) {
        return u32::try_from(id).ok().map(DimensionView::Instance);
    }
    match view.get("direction").and_then(Value::as_str) {
        Some("front") => Some(DimensionView::Front),
        Some("top") => Some(DimensionView::Top),
        Some("left") => Some(DimensionView::Left),
        _ => None,
    }
}

fn direction_label(lang: &crate::i18n::I18n, direction: ProjectionDirection) -> &str {
    match direction {
        ProjectionDirection::Front => lang.t("cube-front", "FRONT"),
        ProjectionDirection::Top => lang.t("cube-top", "TOP"),
        ProjectionDirection::Left => lang.t("cube-left", "LEFT"),
        ProjectionDirection::Back => lang.t("cube-back", "BACK"),
        ProjectionDirection::Bottom => lang.t("cube-bottom", "BOTTOM"),
        ProjectionDirection::Right => lang.t("cube-right", "RIGHT"),
        ProjectionDirection::Inclined { .. } => lang.t("drawing-tree-inclined", "Inclined"),
    }
}

fn section_side_label(lang: &crate::i18n::I18n, direction: ProjectionDirection) -> &str {
    match direction {
        ProjectionDirection::Top => lang.t("drawing-section-from-plus-z", "From +Z"),
        ProjectionDirection::Bottom => lang.t("drawing-section-from-minus-z", "From −Z"),
        _ => direction_label(lang, direction),
    }
}

fn view_entry(
    lang: &crate::i18n::I18n,
    key: DimensionView,
    parent: Option<DimensionView>,
    direction: ProjectionDirection,
    section: bool,
) -> ViewEntry {
    let mut label = if section {
        let mut label = lang.t("drawing-section-tree", "Section contours").to_owned();
        if let DimensionView::Instance(id) = key {
            label.push_str(&format!(" #{id}"));
        }
        label.push_str(&format!(" · {}", section_side_label(lang, direction)));
        label
    } else {
        let mut label = direction_label(lang, direction).to_owned();
        if let DimensionView::Instance(id) = key {
            label.push_str(&format!(" #{id}"));
        }
        label
    };
    if let Some(parent) = parent {
        label.push_str(&format!(" · {} {}", lang.t("drawing-view-parent", "parent"), dimensions::view_label(lang, parent)));
    }
    ViewEntry { key, parent, label }
}

struct SheetRow {
    name: String,
    standard: String,
    format: String,
    page_index: Option<usize>,
    views: Vec<ViewRow>,
    dimensions: Option<Vec<String>>,
    requirements: Option<Vec<String>>,
}

struct ViewRow {
    key: DimensionView,
    label: String,
    depth: usize,
}

struct ViewEntry {
    key: DimensionView,
    parent: Option<DimensionView>,
    label: String,
}

fn nested_views(entries: Vec<ViewEntry>) -> Vec<ViewRow> {
    let keys: BTreeSet<DimensionView> = entries.iter().map(|entry| entry.key).collect();
    let mut used = BTreeSet::new();
    let mut rows = Vec::new();
    collect_views(&entries, None, 0, &keys, &mut used, &mut rows);
    rows
}

fn collect_views(
    entries: &[ViewEntry],
    parent: Option<DimensionView>,
    depth: usize,
    keys: &BTreeSet<DimensionView>,
    used: &mut BTreeSet<DimensionView>,
    rows: &mut Vec<ViewRow>,
) {
    for entry in entries {
        let top = entry.parent.is_none_or(|parent| !keys.contains(&parent));
        let matches = match parent {
            None => top,
            Some(parent) => entry.parent == Some(parent),
        };
        if matches && used.insert(entry.key) {
            rows.push(ViewRow { key: entry.key, label: entry.label.clone(), depth });
            collect_views(entries, Some(entry.key), depth + 1, keys, used, rows);
        }
    }
}

fn metadata_layout(entries: &[Value], lang: &crate::i18n::I18n) -> Vec<ViewEntry> {
    entries
        .iter()
        .filter_map(|view| {
            let key = metadata_view_key(view)?;
            let direction = ProjectionDirection::deserialize(view.get("direction")?).ok()?;
            let parent = view.get("parent").and_then(|value| DimensionView::deserialize(value).ok());
            let mut entry = view_entry(lang, key, parent, direction, view.get("section").is_some());
            if parent.is_none()
                && let Some(source) = view.get("source").and_then(Value::as_object)
            {
                let document = source.get("document").and_then(Value::as_str).unwrap_or_default();
                let level = source.get("level").and_then(Value::as_str);
                let output = source.get("output").and_then(Value::as_str).unwrap_or_default();
                let text = match (document.is_empty(), level) {
                    (false, Some(level)) => format!("{document} [{level}]"),
                    (false, None) => document.to_string(),
                    (true, _) => output.to_string(),
                };
                if !text.is_empty() {
                    entry.label.push_str(&format!(" · {} {text}", lang.t("drawing-view-source", "source")));
                }
            }
            Some(entry)
        })
        .collect()
}

fn preview_layout(page: &DrawingPage, lang: &crate::i18n::I18n) -> Vec<ViewEntry> {
    page.views.iter().map(|view| view_entry(lang, view.key(), view.parent, view.direction, view.is_section())).collect()
}

fn dimension_lines(metadata: Option<&Value>, lang: &crate::i18n::I18n) -> Option<Vec<String>> {
    metadata.and_then(|metadata| metadata.get(METADATA_KEY)).and_then(Value::as_array).map(|dimensions| {
        dimensions
            .iter()
            .enumerate()
            .map(|(index, value)| {
                let Ok(annotation) = DrawingAnnotation::deserialize(value) else { return format!("{}: ?", index + 1) };
                let label = dimensions::annotation_label(lang, &annotation);
                format!("{}: {label} ({})", index + 1, dimensions::view_label(lang, annotation.view()))
            })
            .collect()
    })
}

fn requirement_lines(metadata: Option<&Value>) -> Option<Vec<String>> {
    metadata
        .and_then(|metadata| metadata.get(TECHNICAL_REQUIREMENTS_KEY))
        .and_then(Value::as_array)
        .map(|lines| lines.iter().map(|line| line.as_str().map(str::to_owned).unwrap_or_else(|| line.to_string())).collect())
}

fn linked_view_keys(page: &DrawingPage, view: DimensionView) -> BTreeSet<DimensionView> {
    let mut linked = BTreeSet::from([view]);
    let mut grew = true;
    while grew {
        grew = false;
        for candidate in &page.views {
            if let Some(parent) = candidate.parent
                && linked.contains(&parent)
                && linked.insert(candidate.key())
            {
                grew = true;
            }
        }
    }
    linked
}

/// Views connected to `view` through `parent`, in either direction, transitively.
fn linked_family(page: &DrawingPage, view: DimensionView) -> BTreeSet<DimensionView> {
    let mut family = BTreeSet::from([view]);
    let mut grew = true;
    while grew {
        grew = false;
        for candidate in &page.views {
            let key = candidate.key();
            if family.contains(&key)
                && let Some(parent) = candidate.parent
                && family.insert(parent)
            {
                grew = true;
            }
            if candidate.parent.is_some_and(|parent| family.contains(&parent)) && family.insert(key) {
                grew = true;
            }
        }
    }
    family
}

/// The coordinate axes (0 = X, 1 = Y) shared with the parent or with non-detached
/// directly aligned children.
fn linked_axes(page: &DrawingPage, view: &mcadr_model::drawing::DrawingView) -> BTreeSet<usize> {
    if let Some(side) = view.side {
        return BTreeSet::from([side.axis()]);
    }
    page.views
        .iter()
        .filter(|child| child.parent == Some(view.key()) && !child.detached)
        .filter_map(|child| child.side.map(|side| side.axis()))
        .collect()
}

fn constrained_delta(raw: [f64; 2], axes: &BTreeSet<usize>, shift: bool) -> [f64; 2] {
    let mut delta = raw;
    if shift {
        let axis = match axes.len() {
            0 => None,
            1 => axes.iter().next().copied(),
            _ => Some(if raw[0].abs() >= raw[1].abs() { 1 } else { 0 }),
        };
        if let Some(axis) = axis {
            delta[axis] = 0.0;
        }
    }
    delta
}

fn detached_for_move(page: &DrawingPage, selected: DimensionView, delta: [f64; 2], all: bool) -> BTreeSet<DimensionView> {
    if all {
        return BTreeSet::new();
    }
    let Some(view) = page.views.iter().find(|view| view.key() == selected) else { return BTreeSet::new() };
    let mut detached = BTreeSet::new();
    if view.side.is_some_and(|side| delta[side.axis()] != 0.) {
        detached.insert(selected);
    }
    for child in page.views.iter().filter(|child| child.parent == Some(selected) && !child.detached) {
        if child.side.is_some_and(|side| delta[side.axis()] != 0.) {
            detached.insert(child.key());
        }
    }
    detached
}

fn view_rect(page: &DrawingPage, view: &mcadr_model::drawing::DrawingView, point: impl Fn([f64; 2]) -> Pos2) -> Option<Rect> {
    let [x, y] = view.origin;
    let [w, h] = page.view_size(view)?;
    Some(Rect::from_two_pos(point([x, y]), point([x + w, y + h])))
}

/// Paper area for display, selection and view placement: views may extend above the top edge.
fn page_area(canvas: Rect, paper: Rect) -> Rect {
    Rect::from_min_max(egui::pos2(paper.left(), canvas.top().min(paper.top())), paper.max)
}

fn screen_color(page: &DrawingPage, screen_colors: &BTreeMap<String, [u8; 3]>, element: DrawingElement) -> Color32 {
    let [r, g, b] = screen_colors.get(LayerAssignments::field_key(element)).copied().unwrap_or_else(|| page.sheet.color(element));
    Color32::from_rgb(r, g, b)
}

/// Paints section designation strokes and texts with the sheet fonts, as `paint_page` does.
pub(crate) fn paint_section_mark(
    painter: &egui::Painter,
    fonts: &FontStore,
    page: &DrawingPage,
    screen_colors: &BTreeMap<String, [u8; 3]>,
    mark: &SectionMarkGeometry,
    point: impl Fn([f64; 2]) -> Pos2,
    scale: f32,
) {
    for stroke in &mark.strokes {
        let color = screen_color(page, screen_colors, stroke.element);
        let width = stroke.width_mm as f32 * scale;
        match stroke.geometry {
            Geometry::Line { from, to } => {
                painter.line_segment([point(from), point(to)], Stroke::new(width, color));
            }
            Geometry::Triangle { points } => {
                painter.add(egui::Shape::convex_polygon(points.map(&point).to_vec(), color, egui::Stroke::NONE));
            }
            Geometry::Arc { center, radius_mm, start_rad, sweep_rad } => {
                let points = arc_points(center, radius_mm, start_rad, sweep_rad, &point);
                painter.add(egui::Shape::line(points, Stroke::new(width, color)));
            }
        }
    }
    let mut families = BTreeMap::new();
    for text in &mark.texts {
        let Ok(face) = fonts.resolve_style(&text.style) else { continue };
        let family = families.entry(face.hash().0).or_insert_with(|| crate::fonts::project_family(painter.ctx(), face));
        if let Some(family) = family {
            let color = screen_color(page, screen_colors, text.element);
            crate::fonts::paint_placed(painter, face, family.clone(), text, point(text.anchor), scale, color);
        }
    }
}

fn moved_views(
    page: &DrawingPage,
    keys: &BTreeSet<DimensionView>,
    delta: [f64; 2],
    detach: &BTreeSet<DimensionView>,
) -> Vec<mcadr_model::drawing::DrawingView> {
    page.views
        .iter()
        .map(|view| {
            let mut moved = view.clone();
            if keys.contains(&moved.key()) {
                moved.origin = [moved.origin[0] + delta[0], moved.origin[1] + delta[1]];
            }
            if detach.contains(&moved.key()) {
                moved.detached = true;
            }
            moved
        })
        .collect()
}

fn moved_views_fit(page: &DrawingPage, keys: &BTreeSet<DimensionView>, delta: [f64; 2]) -> bool {
    page.views.iter().filter(|view| keys.contains(&view.key())).all(|view| {
        let mut moved = view.clone();
        moved.origin = [moved.origin[0] + delta[0], moved.origin[1] + delta[1]];
        page.view_fits_sheet(&moved)
    })
}

/// `view` and every view linked to it through `parent`, transitively, all at `scale`. Each scaled
/// view keeps the centre of its frame in sheet millimetres; section contours are centred on
/// their own geometry and keep their cutting plane and supports.
pub(crate) fn scaled_views(page: &DrawingPage, view: DimensionView, scale: f64) -> Vec<mcadr_model::drawing::DrawingView> {
    let linked = linked_view_keys(page, view);
    page.views
        .iter()
        .map(|view| {
            if !linked.contains(&view.key()) {
                return view.clone();
            }
            let mut scaled = view.clone();
            let center = page.view_center(view);
            scaled.scale = scale;
            if let Some(center) = center {
                page.center_view(&mut scaled, center);
            }
            scaled
        })
        .collect()
}

impl Standalone {
    pub(crate) fn open(path: std::path::PathBuf, ctx: egui::Context, sources: OpenModels) -> Self {
        let mut standalone = Self {
            path,
            session: None,
            pending: None,
            loaded: None,
            checking: None,
            replacement: None,
            error: None,
            view: Default::default(),
            selected_sheet: 0,
            rename: None,
            standards: None,
            tree: None,
            orientation: None,
            render_needed: false,
            fragment: None,
            sketch_tool: Default::default(),
            preview: Arc::new(Mutex::new(DrawingPreview::default())),
            isolation: None,
            pages_generation: 0,
        };
        match DrawingSession::open(&standalone.path) {
            Ok(session) => {
                standalone.session = Some(session);
                standalone.start_render(ctx, sources);
            }
            Err(error) => standalone.loaded = Some(Err(error)),
        }
        standalone
    }

    fn render_doc(preview: &mut DrawingPreview, doc: &DrawingDocument, sources: &OpenModels) -> Result<LoadedDrawing, String> {
        let result = preview.render_with(doc, &|path| sources.lookup(path))?;
        LoadedDrawing::from_result(doc, result)
    }

    #[cfg(test)]
    fn load(path: &std::path::Path, sources: &OpenModels) -> Result<LoadedDrawing, String> {
        let doc = DrawingDocument::open(path)?;
        Self::render_doc(&mut DrawingPreview::default(), &doc, sources)
    }

    fn start_render(&mut self, ctx: egui::Context, sources: OpenModels) {
        let Some(session) = &self.session else { return };
        let doc = session.doc().clone();
        let preview = Arc::clone(&self.preview);
        let (tx, pending) = std::sync::mpsc::channel();
        self.pending = Some(pending);
        self.render_needed = false;
        std::thread::spawn(move || {
            let mut preview = preview.lock().unwrap_or_else(|error| error.into_inner());
            let _ = tx.send(Self::render_doc(&mut preview, &doc, &sources));
            ctx.request_repaint();
        });
    }

    fn poll_preview(&mut self) {
        let outcome = self.pending.as_ref().and_then(|receiver| match receiver.try_recv() {
            Ok(result) => Some(Ok(result)),
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
            Err(error) => Some(Err(error)),
        });
        if let Some(outcome) = outcome {
            self.pending = None;
            self.tree = None;
            self.loaded = Some(match outcome {
                Ok(result) => result,
                Err(error) => Err(error.to_string()),
            });
            self.pages_generation = self.pages_generation.wrapping_add(1);
            self.view.section_offset = None;
            self.view.section_letter = None;
        }
    }

    #[cfg(test)]
    pub(crate) fn wait_preview(&mut self) {
        for _ in 0..500 {
            self.poll_preview();
            if self.pending.is_none() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn session(&self) -> Option<&DrawingSession> {
        self.session.as_ref()
    }

    pub(crate) fn doc(&self) -> Option<&DrawingDocument> {
        self.session.as_ref().map(DrawingSession::doc)
    }

    pub(crate) fn is_open(&self) -> bool {
        self.session.is_some()
    }

    pub(crate) fn error_text(&self) -> Option<String> {
        match &self.loaded {
            Some(Err(error)) => Some(error.clone()),
            _ => self.error.clone(),
        }
    }

    pub(crate) fn report_error(&mut self, error: String) {
        self.error = Some(error);
    }

    pub(crate) fn clear_error(&mut self) {
        self.error = None;
    }

    pub(crate) fn is_modified(&self) -> bool {
        self.session.as_ref().is_some_and(DrawingSession::is_modified)
    }

    pub(crate) fn can_undo(&self) -> bool {
        self.session.as_ref().is_some_and(DrawingSession::can_undo)
    }

    pub(crate) fn can_redo(&self) -> bool {
        self.session.as_ref().is_some_and(DrawingSession::can_redo)
    }

    pub(crate) fn save(&mut self) -> Result<(), String> {
        let result = match self.session.as_mut() {
            Some(session) => session.save(),
            None => Err("the drawing is not open".into()),
        };
        match &result {
            Ok(()) => self.error = None,
            Err(error) => self.error = Some(error.clone()),
        }
        result
    }

    pub(crate) fn undo(&mut self) -> Result<(), String> {
        self.restore_history(DrawingSession::undo)
    }

    pub(crate) fn redo(&mut self) -> Result<(), String> {
        self.restore_history(DrawingSession::redo)
    }

    fn restore_history(&mut self, step: fn(&mut DrawingSession) -> Result<(), String>) -> Result<(), String> {
        self.session_edit(step)?;
        self.clear_selection();
        self.rename = None;
        self.clamp_selected_sheet();
        Ok(())
    }

    fn session_edit<R>(&mut self, edit: impl FnOnce(&mut DrawingSession) -> Result<R, String>) -> Result<R, String> {
        let result = match self.session.as_mut() {
            Some(session) => edit(session),
            None => Err("the drawing is not open".into()),
        };
        match &result {
            Ok(_) => {
                // A relink preview is a snapshot of the document before this edit.
                self.checking = None;
                if self.replacement.take().is_some() {
                    self.clear_selection();
                }
                self.tree = None;
                self.orientation = None;
                self.render_needed = true;
                self.error = None;
                self.view.section_offset = None;
                self.view.section_letter = None;
            }
            Err(error) => self.error = Some(error.clone()),
        }
        result
    }

    pub(crate) fn add_sheet(&mut self, standard: &str, format: &str) -> Result<usize, String> {
        let result = self.session_edit(|session| session.add_sheet(standard, format));
        if let Ok(index) = result {
            self.select_sheet(index);
        }
        result
    }

    pub(crate) fn remove_sheet(&mut self, index: usize) -> Result<(), String> {
        let result = self.session_edit(|session| session.remove_sheet(index));
        if result.is_ok() {
            self.clear_selection();
            self.rename = None;
            self.clamp_selected_sheet();
        }
        result
    }

    pub(crate) fn rename_sheet(&mut self, index: usize, name: &str) -> Result<(), String> {
        self.cancel_command();
        self.session_edit(|session| session.rename_sheet(index, name))
    }

    pub(crate) fn update_sheet_format(&mut self, index: usize, format: &str, orientation: Option<&str>) -> Result<(), String> {
        self.cancel_command();
        self.session_edit(|session| session.update_sheet_format(index, format, orientation))
    }

    pub(crate) fn update_sheet_standard(&mut self, index: usize, standard: &str) -> Result<(), String> {
        self.cancel_command();
        self.session_edit(|session| session.update_sheet_standard(index, standard))
    }

    pub(crate) fn add_sheet_copy(&mut self) -> Result<usize, String> {
        let selected = self.selected_sheet();
        let (standard, format) = self
            .doc()
            .and_then(|doc| doc.sheets().get(selected))
            .map(|sheet| {
                (
                    sheet.get("standard").and_then(Value::as_str).unwrap_or("ESKD").to_string(),
                    sheet.get("format").and_then(Value::as_str).unwrap_or("A4").to_string(),
                )
            })
            .unwrap_or_else(|| ("ESKD".to_string(), "A4".to_string()));
        self.add_sheet(&standard, &format)
    }

    pub(crate) fn remove_selected_sheet(&mut self) -> Result<(), String> {
        let index = self.selected_sheet();
        self.remove_sheet(index)
    }

    fn clamp_selected_sheet(&mut self) {
        let len = self.doc().map_or(0, |doc| doc.sheets().len());
        if len == 0 {
            self.selected_sheet = 0;
        } else if self.selected_sheet >= len {
            self.selected_sheet = len - 1;
        }
    }

    pub(crate) fn selected_sheet(&self) -> usize {
        let len = self.doc().map_or(0, |doc| doc.sheets().len());
        if len == 0 { 0 } else { self.selected_sheet.min(len - 1) }
    }

    pub(crate) fn selected_orientation(&mut self) -> Option<mcadr_drawing::sheet::Orientation> {
        let index = self.selected_sheet();
        if let Some((cached, orientation)) = self.orientation
            && cached == index
        {
            return orientation;
        }
        let orientation = self.doc()?.sheet_orientation(index).ok();
        self.orientation = Some((index, orientation));
        orientation
    }

    fn ensure_standards(&mut self) {
        if self.standards.is_none() {
            let root = mcadr_model::workspace::project_root(&self.path);
            self.standards =
                Some(mcadr_model::library::load("drawing", root.as_deref()).entries.iter().map(|entry| entry.name().to_string()).collect());
        }
    }

    pub(crate) fn pages(&self) -> &[DrawingPage] {
        self.current().map_or(&[], |drawing| drawing.preview.pages.as_slice())
    }

    pub(crate) fn selected_view(&self) -> Option<(&DrawingPage, mcadr_model::drawing::DrawingView)> {
        let (index, key) = self.selection()?;
        let page = self.current()?.preview.pages.get(index)?;
        let view = page.views.iter().find(|view| view.key() == key)?;
        Some((page, view.clone()))
    }

    pub(crate) fn view_scale(&self) -> Option<f64> {
        self.view.scale
    }

    pub(crate) fn set_view_scale(&mut self, scale: Option<f64>) {
        self.view.scale = scale;
    }

    pub(crate) fn fragment_selected(&self, doc: &DrawingDocument) -> Option<String> {
        self.fragment.clone().filter(|id| doc.local_sketch(id).is_some()).or_else(|| doc.local_sketches().keys().next().cloned())
    }

    pub(crate) fn select_fragment(&mut self, id: Option<String>) {
        self.fragment = id;
    }

    pub(crate) fn fragment_placing(&self) -> bool {
        self.view.fragment_place.is_some()
    }

    pub(crate) fn toggle_fragment_place(&mut self, id: Option<String>) {
        if id.is_some() {
            self.cancel_command();
        }
        self.view.fragment_place = id;
    }

    pub(crate) fn place_local_fragment(&mut self, sheet: usize, sketch: &str, origin: [f64; 2], scale: f64) -> Result<usize, String> {
        self.session_edit(|session| session.place_local_fragment(sheet, sketch, origin, scale))
    }

    pub(crate) fn place_sketch_view(&mut self, sheet: usize, view: mcadr_model::drawing::SketchView) -> Result<usize, String> {
        self.session_edit(|session| session.place_sketch_view(sheet, view))
    }

    #[cfg(test)]
    pub(crate) fn sketch_view_tool_active(&self) -> bool {
        self.sketch_tool.is_active()
    }

    pub(crate) fn commit_local_sketch(&mut self, id: &str, sketch: mcadr_sketch::Sketch) -> Result<(), String> {
        self.session_edit(|session| session.replace_local_sketch(id, sketch))
    }

    pub(crate) fn command_active(&self) -> bool {
        self.view.dimension.is_some() || self.view.creation.is_some()
    }

    pub(crate) fn cancel_command(&mut self) {
        self.view.creation = None;
        self.view.dimension = None;
        self.view.move_drag = None;
        self.cancel_flat_placement();
    }

    fn cancel_flat_placement(&mut self) {
        self.view.fragment_place = None;
        self.sketch_tool.cancel();
        self.view.sketch_place = None;
    }

    fn preview_ready(&self) -> bool {
        self.pending.is_none() && !self.render_needed && self.replacement.is_none() && self.checking.is_none()
    }

    pub(crate) fn toolbar(&mut self, ui: &mut egui::Ui, lang: &crate::i18n::I18n) {
        if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.cancel_command();
        }
        self.view_toolbar(ui, lang);
        let ready = self.preview_ready() && self.pages().iter().any(|page| !page.dimension_views.is_empty());
        ui.add_enabled_ui(ready, |ui| self.view.dimension_toolbar(ui, lang));
        if self.view.dimension.is_some() {
            self.view.creation = None;
        }
        if self.view.dimension.is_some() || self.view.creation.is_some() {
            self.cancel_flat_placement();
        }
    }

    fn add_dimension(&mut self, name: &str, dimension: DrawingAnnotation) -> Result<(), String> {
        let key = dimension.view();
        let page = self.pages().iter().position(|p| p.name == name && p.dimension_views.contains_key(&key)).ok_or("missing drawing view")?;
        let sheet = self.session_edit(|session| {
            session.edit(|doc| {
                let (index, sheet) = doc
                    .sheets_mut()
                    .iter_mut()
                    .enumerate()
                    .find(|(_, s)| s.get("name").and_then(Value::as_str) == Some(name))
                    .ok_or("missing drawing sheet")?;
                let metadata = sheet
                    .entry("metadata")
                    .or_insert_with(|| Value::Object(serde_json::Map::new()))
                    .as_object_mut()
                    .ok_or("invalid sheet metadata")?;
                metadata
                    .entry(METADATA_KEY)
                    .or_insert_with(|| Value::Array(Vec::new()))
                    .as_array_mut()
                    .ok_or("invalid drawing dimensions")?
                    .push(serde_json::to_value(dimension).map_err(|e| e.to_string())?);
                Ok(index)
            })
        })?;
        self.selected_sheet = sheet;
        self.view.selected_view = Some((page, key));
        Ok(())
    }

    fn move_views(
        &mut self,
        name: &str,
        old: &[mcadr_model::drawing::DrawingView],
        views: Vec<mcadr_model::drawing::DrawingView>,
    ) -> Result<(), String> {
        let old_by: BTreeMap<DimensionView, &mcadr_model::drawing::DrawingView> = old.iter().map(|view| (view.key(), view)).collect();
        let changed: BTreeMap<DimensionView, mcadr_model::drawing::DrawingView> = views
            .iter()
            .filter_map(|new| {
                let old = old_by.get(&new.key())?;
                (new.origin != old.origin || new.detached != old.detached).then(|| (new.key(), new.clone()))
            })
            .collect();
        if changed.is_empty() {
            return Ok(());
        }
        let shifts: BTreeMap<DimensionView, [f64; 2]> = changed
            .iter()
            .filter_map(|(key, new)| {
                let old = old_by.get(key)?;
                (new.origin != old.origin).then(|| (*key, [new.origin[0] - old.origin[0], new.origin[1] - old.origin[1]]))
            })
            .collect();
        self.session_edit(|session| {
            session.edit(|doc| {
                let index = doc
                    .sheets()
                    .iter()
                    .position(|sheet| sheet.get("name").and_then(Value::as_str) == Some(name))
                    .ok_or_else(|| format!("unknown drawing sheet `{name}`"))?;
                let metadata = doc.sheets_mut()[index].get_mut("metadata").and_then(Value::as_object_mut).ok_or("missing sheet metadata")?;
                let entries = metadata.get_mut(VIEWS_KEY).and_then(Value::as_array_mut).ok_or("missing drawing views")?;
                for entry in entries {
                    if let Some(key) = metadata_view_key(entry)
                        && let Some(new) = changed.get(&key)
                        && let Some(object) = entry.as_object_mut()
                    {
                        object.insert("origin".into(), serde_json::json!(new.origin));
                        if new.detached {
                            object.insert("detached".into(), serde_json::json!(true));
                        } else {
                            object.remove("detached");
                        }
                    }
                }
                if let Some(dimensions) = metadata.get_mut(METADATA_KEY).and_then(Value::as_array_mut) {
                    for value in dimensions {
                        let Ok(mut annotation) = serde_json::from_value::<DrawingAnnotation>(value.clone()) else { continue };
                        if let Some([dx, dy]) = shifts.get(&annotation.view()) {
                            let [x, y] = annotation.placement();
                            annotation.set_placement([x + dx, y + dy]);
                            *value = serde_json::to_value(annotation).map_err(|error| error.to_string())?;
                        }
                    }
                }
                Ok(())
            })
        })
    }

    pub(crate) fn scale_selected_view(&mut self, scale: f64) -> Result<(), String> {
        self.cancel_command();
        let Some((page, view)) = self.selected_view() else { return Err("no drawing view selected".into()) };
        let scaled = scaled_views(page, view.key(), scale);
        let changed: BTreeMap<DimensionView, mcadr_model::drawing::DrawingView> =
            page.views.iter().zip(scaled).filter(|(old, new)| *old != new).map(|(old, new)| (old.key(), new)).collect();
        let sheet_name = page.name.clone();
        self.session_edit(|session| {
            session.edit(|doc| {
                let index = doc
                    .sheets()
                    .iter()
                    .position(|sheet| sheet.get("name").and_then(serde_json::Value::as_str) == Some(sheet_name.as_str()))
                    .ok_or_else(|| format!("unknown drawing sheet `{sheet_name}`"))?;
                let metadata =
                    doc.sheets_mut()[index].get_mut("metadata").and_then(serde_json::Value::as_object_mut).ok_or("missing sheet metadata")?;
                let views = metadata.get_mut(VIEWS_KEY).and_then(serde_json::Value::as_array_mut).ok_or("missing drawing views")?;
                for entry in views {
                    let Some(key) = metadata_view_key(entry) else { continue };
                    let Some(new) = changed.get(&key) else { continue };
                    let Some(object) = entry.as_object_mut() else { continue };
                    object.insert("scale".into(), serde_json::json!(new.scale));
                    object.insert("origin".into(), serde_json::json!(new.origin));
                }
                Ok(())
            })
        })
    }

    #[cfg(test)]
    pub(crate) fn select_view(&mut self, index: usize, key: DimensionView) {
        if self.view.selected_view != Some((index, key)) {
            self.view.section_offset = None;
            self.view.section_letter = None;
        }
        self.view.selected_view = Some((index, key));
        let name = self.pages().get(index).map(|page| page.name.clone());
        let sheet = name.and_then(|name| {
            self.doc().and_then(|doc| doc.sheets().iter().position(|sheet| sheet.get("name").and_then(Value::as_str) == Some(name.as_str())))
        });
        self.selected_sheet = sheet.unwrap_or(index);
        self.clamp_selected_sheet();
    }

    pub(crate) fn select_sheet(&mut self, index: usize) {
        self.clear_selection();
        self.selected_sheet = index;
        self.rename = None;
        self.clamp_selected_sheet();
    }

    pub(crate) fn clear_selection(&mut self) {
        self.cancel_command();
        self.view.selected_view = None;
        self.view.selected_edge = None;
        self.view.section_offset = None;
        self.view.section_letter = None;
        self.isolation = None;
    }

    fn sheet_tree(&self, lang: &crate::i18n::I18n) -> Vec<SheetRow> {
        let Some(doc) = self.doc() else { return Vec::new() };
        let pages = self.pages();
        doc.sheets()
            .iter()
            .map(|sheet| {
                let name = sheet.get("name").and_then(Value::as_str).unwrap_or("?").to_string();
                let metadata = sheet.get("metadata");
                let views = metadata.and_then(|metadata| metadata.get(VIEWS_KEY)).and_then(Value::as_array).filter(|views| !views.is_empty());
                let views = match views {
                    Some(views) => nested_views(metadata_layout(views, lang)),
                    None => pages.iter().find(|page| page.name == name).map_or_else(Vec::new, |page| nested_views(preview_layout(page, lang))),
                };
                let page_index = pages.iter().position(|page| page.name == name);
                SheetRow {
                    standard: sheet.get("standard").and_then(Value::as_str).unwrap_or_default().to_string(),
                    format: sheet.get("format").and_then(Value::as_str).unwrap_or_default().to_string(),
                    name,
                    page_index,
                    views,
                    dimensions: dimension_lines(metadata, lang),
                    requirements: requirement_lines(metadata),
                }
            })
            .collect()
    }

    fn sync_selected_sheet(&mut self) {
        let Some((page_index, _)) = self.view.selected_view else { return };
        let name = self.current().and_then(|drawing| drawing.preview.pages.get(page_index)).map(|page| page.name.clone());
        if let Some(name) = name {
            let sheet =
                self.doc().and_then(|doc| doc.sheets().iter().position(|sheet| sheet.get("name").and_then(Value::as_str) == Some(name.as_str())));
            self.selected_sheet = sheet.unwrap_or(page_index);
            self.clamp_selected_sheet();
        }
    }

    pub(crate) fn show_tree(&mut self, ui: &mut egui::Ui, lang: &crate::i18n::I18n) {
        if self.session.is_none() {
            if let Some(error) = &self.error {
                ui.colored_label(ui.visuals().error_fg_color, error);
            }
            return;
        }
        self.clamp_selected_sheet();
        let selected = self.selected_sheet();
        self.ensure_standards();
        if self.tree.as_ref().is_none_or(|(code, _)| code != lang.code()) {
            self.tree = Some((lang.code().to_owned(), self.sheet_tree(lang)));
        }
        let Some((_, rows)) = &self.tree else { return };
        let Some(row) = rows.get(selected) else { return };
        let standards = self.standards.as_deref().unwrap_or_default();
        let selected_view = self.view.selected_view;
        let mut rename = self.rename.take();
        let mut sheet_click = None;
        let mut view_click = None;
        let mut start_rename = None;
        let mut commit_rename = None;
        let mut cancel_rename = false;
        let mut add = false;
        let mut remove = false;
        let mut standard_change = None;
        let tree_height = (ui.available_height() - 140.0).max(120.0);
        egui::ScrollArea::vertical().max_height(tree_height).id_salt("drawing-document-tree").auto_shrink([false, true]).show(ui, |ui| {
            for (index, row) in rows.iter().enumerate() {
                let title = format!("{} — {} {}", row.name, row.standard, row.format);
                if ui.selectable_label(selected == index, title).clicked() {
                    sheet_click = Some(index);
                }
                if row.views.is_empty() && row.dimensions.is_none() && row.requirements.is_none() {
                    continue;
                }
                ui.indent(("drawing-sheet-details", index), |ui| {
                    for view in &row.views {
                        ui.horizontal(|ui| {
                            if view.depth > 0 {
                                ui.add_space(view.depth as f32 * 16.0);
                            }
                            let on = row.page_index.is_some_and(|page| selected_view == Some((page, view.key)));
                            if ui.selectable_label(on, view.label.as_str()).clicked() {
                                view_click = Some((index, row.page_index, view.key));
                            }
                        });
                    }
                    if let Some(dimensions) = &row.dimensions {
                        ui.label(format!("{}: {}", lang.t("drawing-dimensions", "Dimensions"), dimensions.len()));
                        for dimension in dimensions {
                            ui.weak(dimension.as_str());
                        }
                    }
                    if let Some(requirements) = &row.requirements {
                        ui.label(format!("{}: {}", lang.t("drawing-technical-requirements", "Technical requirements"), requirements.len()));
                        for line in requirements {
                            ui.weak(line.as_str());
                        }
                    }
                });
            }
        });
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            if ui.button(lang.t("drawing-sheet-add", "Add sheet")).clicked() {
                add = true;
            }
            if ui.add_enabled(rows.len() > 1, egui::Button::new(lang.t("drawing-sheet-remove", "Remove sheet"))).clicked() {
                remove = true;
            }
        });
        ui.horizontal_wrapped(|ui| {
            if let Some((index, text)) = &mut rename {
                if *index == selected {
                    ui.label(lang.t("drawing-sheet-name", "Name"));
                    let response = ui.add(egui::TextEdit::singleline(text).id_salt("drawing-sheet-rename").desired_width(140.0));
                    let escape = ui.input(|input| input.key_pressed(egui::Key::Escape));
                    let enter = ui.input(|input| input.key_pressed(egui::Key::Enter));
                    let clicked = ui.button(lang.t("drawing-sheet-rename", "Rename")).clicked();
                    if escape {
                        cancel_rename = true;
                    } else if clicked || enter || response.lost_focus() {
                        commit_rename = Some((*index, text.clone()));
                    }
                }
            } else if ui.button(lang.t("drawing-sheet-rename", "Rename")).clicked() {
                start_rename = Some((selected, row.name.clone()));
            }
            ui.label(lang.t("drawing-sheet-standard", "Standard"));
            egui::ComboBox::from_id_salt("drawing-sheet-standard").selected_text(&row.standard).show_ui(ui, |ui| {
                for name in standards {
                    if ui.selectable_label(*name == row.standard, name).clicked() && *name != row.standard {
                        standard_change = Some(name.clone());
                        ui.close();
                    }
                }
            });
        });
        if let Some((index, text)) = start_rename {
            rename = Some((index, text));
        }
        if cancel_rename {
            rename = None;
        }
        if let Some((index, text)) = commit_rename {
            if self.rename_sheet(index, &text).is_ok() {
                rename = None;
            } else {
                rename = Some((index, text));
            }
        }
        if let Some(index) = sheet_click {
            self.select_sheet(index);
            rename = None;
        }
        if let Some((sheet, page_index, key)) = view_click {
            let command = self.view.creation.take();
            self.select_sheet(sheet);
            self.view.section_offset = None;
            self.view.section_letter = None;
            self.view.creation = command;
            self.view.selected_view = page_index.map(|page| (page, key));
            rename = None;
        }
        if add {
            let _ = self.add_sheet_copy();
            rename = None;
        }
        if remove {
            let _ = self.remove_selected_sheet();
            rename = None;
        }
        if let Some(name) = standard_change {
            let _ = self.update_sheet_standard(selected, &name);
        }
        self.rename = rename;
        self.clamp_selected_sheet();
        if let Some(error) = &self.error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
    }

    pub(crate) fn selection(&self) -> Option<(usize, mcadr_model::drawing::dimensions::DimensionView)> {
        self.view.selected_view
    }

    pub(crate) fn selected_edge(&self) -> Option<TopoId> {
        self.view.selected_edge
    }

    pub(crate) fn target(&self) -> Option<&mcadr_model::drawing::ViewTarget> {
        let (index, key) = self.selection()?;
        self.current()?.preview.pages.get(index)?.targets.get(&key)
    }

    fn current(&self) -> Option<&LoadedDrawing> {
        self.replacement.as_ref().map(|r| &r.drawing).or_else(|| self.loaded.as_ref()?.as_ref().ok())
    }

    /// Re-reads the drawing and its linked models, asking about unsaved changes; keeps the view
    /// and clamps the selected sheet.
    pub(crate) fn refresh(&mut self, ctx: &egui::Context, lang: &crate::i18n::I18n, sources: OpenModels) {
        let modified = self.is_modified();
        #[cfg(test)]
        assert!(!modified, "a test must save the drawing before refresh to avoid a native dialog");
        let cancel = modified
            && rfd::MessageDialog::new()
                .set_title("MCADR")
                .set_description(lang.t("drawing-reload-unsaved", "The drawing has unsaved changes. Reload and discard them?"))
                .set_buttons(rfd::MessageButtons::YesNo)
                .show()
                != rfd::MessageDialogResult::Yes;
        if cancel {
            return;
        }
        let selected_sheet = self.selected_sheet;
        let mut next = Self::open(self.path.clone(), ctx.clone(), sources);
        self.clear_selection();
        next.view = std::mem::take(&mut self.view);
        *self = next;
        self.selected_sheet = selected_sheet;
        self.clamp_selected_sheet();
        self.rename = None;
    }

    pub(crate) fn show(
        &mut self,
        ui: &mut egui::Ui,
        colors: &BTreeMap<String, [u8; 3]>,
        lang: &crate::i18n::I18n,
        pick: impl FnOnce(Option<PathBuf>) -> Option<PathBuf>,
        mut sources: impl FnMut() -> OpenModels,
    ) {
        if let Some(rx) = &self.checking {
            match rx.try_recv() {
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    ui.spinner();
                    return;
                }
                Ok(Ok(candidate)) => {
                    self.clear_selection();
                    self.replacement = Some(candidate);
                    self.pages_generation = self.pages_generation.wrapping_add(1);
                    self.view.section_offset = None;
                    self.view.section_letter = None;
                }
                Ok(Err(error)) => self.error = Some(error),
                Err(error) => self.error = Some(error.to_string()),
            }
            self.checking = None;
            self.tree = None;
        }
        self.poll_preview();
        if let Some(candidate) = self.replacement.take() {
            ui.label(&candidate.description);
            let mut save_clicked = false;
            let mut cancel = false;
            ui.horizontal(|ui| {
                if ui.button(lang.t("drawing-relink-save", "Save replacement on all sheets")).clicked() {
                    save_clicked = true;
                } else if ui.button(lang.t("cancel", "Cancel")).clicked() {
                    cancel = true;
                }
            });
            if save_clicked {
                let changed = lang.t("drawing-relink-changed", "Drawing changed on disk. Cancel and refresh.");
                let result = match self.session.as_mut() {
                    Some(session) => candidate.save(&self.path, session, changed),
                    None => Err("the drawing is not open".into()),
                };
                match result {
                    Ok(()) => {
                        self.loaded = Some(Ok(candidate.drawing));
                        self.pending = None;
                        self.render_needed = false;
                        self.error = None;
                        self.pages_generation = self.pages_generation.wrapping_add(1);
                        self.view.section_offset = None;
                        self.view.section_letter = None;
                    }
                    Err(error) => {
                        self.error = Some(error);
                        self.replacement = Some(candidate);
                    }
                }
            } else if cancel {
                self.clear_selection();
                self.error = None;
            } else {
                self.replacement = Some(candidate);
            }
            if let Some(error) = &self.error {
                ui.colored_label(ui.visuals().error_fg_color, error);
            }
            if let Some(candidate) = &self.replacement {
                candidate.drawing.preview.show(ui, &mut self.view, colors, |_, _| false);
            }
            if self.replacement.is_none() {
                self.tree = None;
            }
            self.sync_selected_sheet();
            if self.replacement.is_some() {
                return;
            }
        }
        self.arrow_projection(ui);
        let mut pick = Some(pick);
        let template = self.sketch_tool.panel(ui, lang, &self.path, |dir| pick.take()?(dir), &mut sources);
        self.view.sketch_place = template;
        if self.sketch_tool.is_active() {
            self.view.creation = None;
            self.view.dimension = None;
            self.view.move_drag = None;
            self.view.fragment_place = None;
        }
        self.creation_panel(ui, lang, |dir| pick.take()?(dir), &mut sources);
        if self.view.creation.is_some() {
            self.cancel_flat_placement();
        }
        self.view.dimension_panel(ui, lang);
        self.section_panel(ui, lang, &mut sources);
        let reload = ui
            .horizontal(|ui| {
                self.orientation_menu(ui, lang, &mut sources);
                let clicked = ui.button(lang.t("drawing-reload", "Refresh drawing")).clicked();
                ui.label(self.path.file_name().unwrap_or_default().to_string_lossy()).on_hover_text(self.path.display().to_string());
                clicked
            })
            .inner;
        if reload {
            self.refresh(ui.ctx(), lang, sources());
            return;
        }
        if let Some(error) = &self.error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
        let mut chosen = None;
        if let Some(drawing) = self.current()
            && !drawing.warnings.is_empty()
        {
            egui::ScrollArea::vertical().max_height(140.0).show(ui, |ui| {
                for (old, reasons) in &drawing.warnings {
                    ui.push_id(old, |ui| {
                        ui.horizontal(|ui| {
                            if self.replacement.is_none() && ui.button(lang.t("drawing-relink", "Locate file…")).clicked() {
                                chosen = Some(old.clone());
                            }
                            ui.colored_label(ui.visuals().warn_fg_color, old.display().to_string());
                        });
                        ui.label(&reasons[0]).on_hover_text(reasons.join("\n"));
                    });
                }
            });
        }
        if let Some(old) = chosen
            && let Some(file) = pick.and_then(|pick| pick(self.path.parent().map(Path::to_path_buf)))
            && let Some(base) = self.doc().cloned()
        {
            let (tx, rx) = std::sync::mpsc::channel();
            self.cancel_command();
            self.checking = Some(rx);
            self.error = None;
            let path = self.path.clone();
            let ctx = ui.ctx().clone();
            let models = sources();
            std::thread::spawn(move || {
                let _ = tx.send(Replacement::prepare(&path, &base, &old, &file, &models));
                ctx.request_repaint();
            });
        }
        match &self.loaded {
            Some(Ok(drawing)) => {
                for page in drawing.preview.pages.iter().filter(|p| !p.unresolved_dimensions.is_empty()) {
                    for dimension in page.lost_dimensions() {
                        let view = dimension.view();
                        let [x, y] = dimension.placement();
                        let reason = if page.dimension_views.contains_key(&view) {
                            lang.t("drawing-repair-anchor", "Dimension anchors unavailable on this view")
                        } else {
                            lang.t("drawing-repair-view", "Dimension view missing")
                        };
                        let label = dimensions::view_label(lang, view);
                        ui.colored_label(ui.visuals().error_fg_color, format!("{reason} · {} · {label} · ({x:.2}, {y:.2})", page.name));
                    }
                }
                let ready = self.preview_ready();
                let action = ui.add_enabled_ui(ready, |ui| drawing.preview.show(ui, &mut self.view, colors, |_, _| false)).inner;
                if let Some(DrawingAction::Create(view)) = action {
                    let models = sources();
                    let lookup = |path: &Path| models.lookup(path);
                    if let Err(error) = self.commit_view(*view, &lookup) {
                        self.error = Some(error);
                    }
                } else if let Some(DrawingAction::AddDimension(page, dimension)) = action {
                    let name = page.name.clone();
                    if let Err(error) = self.add_dimension(&name, dimension) {
                        self.cancel_command();
                        self.error = Some(error);
                    }
                } else if let Some(DrawingAction::Move(page, views)) = action {
                    let name = page.name.clone();
                    let old = page.views.clone();
                    if let Err(error) = self.move_views(&name, &old, views) {
                        self.error = Some(error);
                    }
                } else if let Some(DrawingAction::PlaceFragment(page, origin)) = action {
                    let name = page.name.clone();
                    let Some(sketch) = self.view.fragment_place.clone() else { return };
                    let Some(sheet) = self.doc().and_then(|doc| doc.sheets().iter().position(|sheet| sheet["name"] == name)) else {
                        self.error = Some(format!("unknown drawing sheet `{name}`"));
                        return;
                    };
                    let scale = self.view_scale().unwrap_or(1.0);
                    if let Err(error) = self.place_local_fragment(sheet, &sketch, origin, scale) {
                        self.error = Some(error);
                    }
                } else if let Some(DrawingAction::PlaceSketchView(page, origin)) = action {
                    let name = page.name.clone();
                    let Some(mut view) = self.view.sketch_place.clone() else { return };
                    let Some(sheet) = self.doc().and_then(|doc| doc.sheets().iter().position(|sheet| sheet["name"] == name)) else {
                        self.error = Some(format!("unknown drawing sheet `{name}`"));
                        return;
                    };
                    view.origin = origin;
                    view.scale = self.view_scale().unwrap_or(1.0);
                    if let Err(error) = self.place_sketch_view(sheet, view) {
                        self.error = Some(error);
                    }
                }
            }
            Some(Err(error)) => {
                ui.colored_label(ui.visuals().error_fg_color, error);
            }
            None => {
                ui.spinner();
            }
        }
        self.sync_selected_sheet();
        if self.render_needed && self.session.is_some() {
            self.start_render(ui.ctx().clone(), sources());
        }
    }
}

impl Preview {
    pub fn new(session: &mcadr_model::Session) -> Result<Self, String> {
        let (pages, fonts) = session.drawing_pages()?;
        Ok(Self { pages, fonts })
    }

    /// Paints the visible sheets on one canvas and reports the sheet and source picked.
    pub(crate) fn show(
        &self,
        ui: &mut egui::Ui,
        view: &mut DrawingView,
        screen_colors: &BTreeMap<String, [u8; 3]>,
        selected: impl Fn(&DrawingPage, TopoId) -> bool,
    ) -> Option<DrawingAction<'_>> {
        let size = self
            .pages
            .iter()
            .fold([0.0_f64; 2], |size, page| [size[0].max(page.sheet.origin_x_mm + page.sheet.size_mm[0]), size[1].max(page.sheet.size_mm[1])]);
        let (rect, response) = ui.allocate_exact_size(ui.available_size().max(Vec2::splat(1.0)), egui::Sense::click_and_drag());
        if (view.fragment_place.is_some() || view.sketch_place.is_some()) && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            view.fragment_place = None;
            view.sketch_place = None;
            ui.ctx().request_repaint();
        }
        if !view.canvas.adjusted || view.dimension.is_none() && view.creation.is_none() && response.double_clicked() {
            view.canvas.fit(size, rect);
        }
        let fit = view.canvas.fit_scale;
        view.canvas.navigate(ui, &response, fit / 16.0..=fit * 32.0);
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 0.0, ui.visuals().extreme_bg_color);
        let pointer = (response.clicked() && (view.dimension.is_some() || view.creation.is_some() || !response.double_clicked()))
            .then(|| response.interact_pointer_pos())
            .flatten();
        let initial_selection = view.selected_view;
        let selected_parent = initial_selection.and_then(|(sheet, key)| self.pages.get(sheet)?.views.iter().find(|view| view.key() == key).cloned());
        let placing = view.creation.as_ref().is_some_and(|cmd| cmd.placing(selected_parent));
        let placing_fragment = view.fragment_place.is_some();
        let placing_sketch = view.sketch_place.is_some();
        if response.clicked() && !placing && !placing_fragment && !placing_sketch {
            view.selected_view = None;
            view.selected_edge = None;
            view.section_offset = None;
            view.section_letter = None;
            ui.ctx().request_repaint();
        }
        let hover = response.hover_pos();
        let mut pick = None;
        let drag_enabled = view.creation.is_none() && view.dimension.is_none() && view.placement.is_none() && !placing_fragment && !placing_sketch;
        let press_origin = ui.input(|input| input.pointer.press_origin());
        let latest_pointer = ui.input(|input| input.pointer.latest_pos());
        let (ctrl, shift) = ui.input(|input| (input.modifiers.ctrl, input.modifiers.shift));
        if drag_enabled
            && response.drag_started_by(egui::PointerButton::Primary)
            && let Some(origin) = press_origin
        {
            for (index, page) in self.pages.iter().enumerate() {
                let point = |[x, y]: [f64; 2]| view.canvas.screen(rect, [x + page.sheet.origin_x_mm, y]);
                let paper = Rect::from_two_pos(point([0.0, 0.0]), point(page.sheet.size_mm));
                if !page_area(rect, paper).contains(origin) {
                    continue;
                }
                let under = |v: &mcadr_model::drawing::DrawingView| view_rect(page, v, point).is_some_and(|rect| rect.expand(3.).contains(origin));
                let selected = initial_selection
                    .filter(|(sheet, _)| *sheet == index)
                    .map(|(_, key)| key)
                    .filter(|key| page.views.iter().any(|v| v.key() == *key && under(v)));
                let key = selected.or_else(|| {
                    let mut hits = page.views.iter().filter(|v| under(v));
                    match (hits.next(), hits.next()) {
                        (Some(v), None) => Some(v.key()),
                        _ => None,
                    }
                });
                if let Some(key) = key {
                    let axes = page.views.iter().find(|candidate| candidate.key() == key).map_or_else(BTreeSet::new, |view| linked_axes(page, view));
                    if view.selected_view != Some((index, key)) {
                        view.section_offset = None;
                        view.section_letter = None;
                    }
                    view.selected_view = Some((index, key));
                    view.selected_edge = None;
                    view.move_drag = Some(ViewMove {
                        page: index,
                        selected: key,
                        family: linked_family(page, key),
                        start: view.canvas.local(rect, origin, [page.sheet.origin_x_mm, 0.0]),
                        delta: [0.0, 0.0],
                        all: ctrl,
                        axes,
                    });
                }
                break;
            }
        }
        if view.move_drag.is_some() && response.dragged_by(egui::PointerButton::Primary) {
            let page_index = view.move_drag.as_ref().map(|drag| drag.page);
            if let (Some(at), Some(page_index)) = (latest_pointer, page_index) {
                let local = self.pages.get(page_index).map(|page| view.canvas.local(rect, at, [page.sheet.origin_x_mm, 0.0]));
                if let (Some(local), Some(drag)) = (local, &mut view.move_drag) {
                    let raw = [local[0] - drag.start[0], local[1] - drag.start[1]];
                    drag.delta = constrained_delta(raw, &drag.axes, shift);
                    drag.all = ctrl;
                }
            }
        }
        if response.drag_stopped_by(egui::PointerButton::Primary)
            && let Some(mut drag) = view.move_drag.take()
        {
            if let (Some(at), Some(page)) = (latest_pointer, self.pages.get(drag.page)) {
                let local = view.canvas.local(rect, at, [page.sheet.origin_x_mm, 0.0]);
                drag.delta = [local[0] - drag.start[0], local[1] - drag.start[1]];
            }
            drag.delta = constrained_delta(drag.delta, &drag.axes, shift);
            drag.all = ctrl;
            let keys = drag.keys();
            if drag.delta != [0.0, 0.0]
                && let Some(page) = self.pages.get(drag.page)
                && moved_views_fit(page, &keys, drag.delta)
            {
                let detach = detached_for_move(page, drag.selected, drag.delta, drag.all);
                pick = Some(DrawingAction::Move(page, moved_views(page, &keys, drag.delta, &detach)));
            }
        }
        for (index, page) in self.pages.iter().enumerate() {
            let point = |[x, y]: [f64; 2]| view.canvas.screen(rect, [x + page.sheet.origin_x_mm, y]);
            let paper = Rect::from_two_pos(point([0.0, 0.0]), point(page.sheet.size_mm));
            let area = page_area(rect, paper);
            if !painter.clip_rect().intersects(area) {
                continue;
            }
            let pixel = ui.pixels_per_point().recip();
            painter.rect(paper, 0.0, Color32::WHITE, Stroke::new(pixel, Color32::from_gray(128)), egui::StrokeKind::Inside);
            let painter = painter.with_clip_rect(area);
            let pointer = pointer.filter(|&at| area.contains(at));
            let scale = view.canvas.scale as f32;
            let select_pointer = pointer.filter(|_| view.dimension.is_none() && view.placement.is_none() && !placing && !placing_fragment);
            if placing_fragment
                && response.clicked()
                && let Some(at) = response.interact_pointer_pos().filter(|&at| paper.contains(at))
            {
                let local = view.canvas.local(rect, at, [page.sheet.origin_x_mm, 0.0]);
                pick = Some(DrawingAction::PlaceFragment(page, local));
            }
            if placing_sketch
                && response.clicked()
                && let Some(at) = response.interact_pointer_pos().filter(|&at| paper.contains(at))
            {
                let local = view.canvas.local(rect, at, [page.sheet.origin_x_mm, 0.0]);
                pick = Some(DrawingAction::PlaceSketchView(page, local));
            }
            if !page.views.is_empty() {
                let bounds = |v: &mcadr_model::drawing::DrawingView| view_rect(page, v, point);
                if let Some(at) = select_pointer {
                    let mut hits = page.views.iter().filter(|v| bounds(v).is_some_and(|rect| rect.expand(3.).contains(at)));
                    if let Some(v) = hits.next()
                        && hits.next().is_none()
                    {
                        if view.selected_view != Some((index, v.key())) {
                            view.section_offset = None;
                            view.section_letter = None;
                        }
                        view.selected_view = Some((index, v.key()));
                    }
                }
                if let Some((selected_page, key)) = &view.selected_view
                    && *selected_page == index
                    && let Some(rect) = page.views.iter().find(|v| v.key() == *key).and_then(bounds)
                {
                    painter.rect_stroke(rect.expand(3.), 0., Stroke::new(1.5, SELECTED), egui::StrokeKind::Outside);
                }
            }
            let mut overlay = None;
            if let Some(tool) = &mut view.dimension
                && view.repair.as_ref().is_none_or(|(name, _)| name == &page.name)
            {
                let cursor =
                    pointer.or(hover).filter(|&at| paper.contains(at)).map(|at| (at, view.canvas.local(rect, at, [page.sheet.origin_x_mm, 0.0])));
                if let Some(mut placement) = tool.on_page(page, &painter, point, cursor, pointer.is_some()) {
                    overlay = page.preview_annotation(&placement.dimension, &self.fonts);
                    if placement.confirmed
                        && let Some(overlay) = &overlay
                        && overlay.can_place(page)
                        && let Some(resolved) = overlay.placement
                    {
                        placement.dimension.set_placement(resolved);
                        tool.finish(resolved);
                        pick = Some(DrawingAction::AddDimension(page, placement.dimension));
                        if view.repair.is_some() {
                            view.dimension = None;
                        }
                    }
                }
            }
            let contour =
                view.selected_view.filter(|(sheet, _)| *sheet == index).and_then(|(_, key)| page.targets.get(&key)).map(|target| &target.contour);
            if let Some(id) =
                self.paint_page(page, screen_colors, overlay.as_ref(), &painter, &mut view.cap_texture, point, scale, select_pointer, contour, |id| {
                    selected(page, id) || contour.is_some() && view.selected_edge == Some(id)
                })
            {
                if contour.is_some() {
                    view.selected_edge = Some(id);
                } else {
                    pick = Some(DrawingAction::Select(page, id));
                }
            }
            if let Some(drag) = view.move_drag.as_ref().filter(|drag| drag.page == index && drag.delta != [0.0, 0.0]) {
                let keys = drag.keys();
                let stroke = placement::preview_stroke(moved_views_fit(page, &keys, drag.delta));
                let detach = detached_for_move(page, drag.selected, drag.delta, drag.all);
                for moved in moved_views(page, &keys, drag.delta, &detach).into_iter().filter(|moved| keys.contains(&moved.key())) {
                    page.for_each_view_segment(&moved, |line| {
                        painter.line_segment(line.map(&point), stroke);
                    });
                }
            }
            if let Some(cmd) = &mut view.creation
                && let Some(at) = pointer.or(hover).filter(|&p| area.contains(p))
            {
                let local = view.canvas.local(rect, at, [page.sheet.origin_x_mm, 0.]);
                let parent = initial_selection
                    .filter(|(sheet, _)| *sheet == index)
                    .and_then(|(_, key)| page.views.iter().find(|view| view.key() == key).cloned());
                let hover_pos = hover.filter(|&p| area.contains(p));
                if let Some(candidate) =
                    cmd.preview(page, parent, view.scale, scale, &painter, &self.fonts, screen_colors, point, local, hover_pos, pointer)
                    && pointer.is_some()
                {
                    pick = Some(DrawingAction::Create(Box::new(candidate)));
                }
            }
            if let Some(tool) = &mut view.placement {
                let local = |at| view.canvas.local(rect, at, [page.sheet.origin_x_mm, 0.0]);
                if let Some(views) = tool.show(page, &painter, point, hover.filter(|&p| area.contains(p)).map(local), pointer.map(local)) {
                    pick = Some(DrawingAction::Views(page, views));
                    view.placement = None;
                }
            }
            let blocked = overlay.as_ref().map_or_else(|| page.blocked_dimensions(), |overlay| overlay.blocked.as_slice());
            for &placement in page.unresolved_dimensions.iter().chain(blocked) {
                painter.text(point(placement), egui::Align2::CENTER_CENTER, "?", egui::FontId::proportional(16.0), ui.visuals().error_fg_color);
            }
        }
        pick
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_page(
        &self,
        page: &DrawingPage,
        screen_colors: &BTreeMap<String, [u8; 3]>,
        preview: Option<&DimensionOverlay>,
        painter: &egui::Painter,
        cap: &mut Option<egui::TextureHandle>,
        point: impl Fn([f64; 2]) -> Pos2,
        scale: f32,
        pointer: Option<Pos2>,
        contour: Option<&std::ops::Range<usize>>,
        selected: impl Fn(TopoId) -> bool,
    ) -> Option<TopoId> {
        let pixels_per_point = painter.ctx().pixels_per_point();
        let pixel = pixels_per_point.recip();
        let mut pick = None;
        let mut distance = 6.0_f32.powi(2);
        let clip = painter.clip_rect();
        let color = |element| screen_color(page, screen_colors, element);
        for line in &page.sheet.lines {
            let [from, to] = line.stroke_endpoints().map(&point);
            let width = line.width_mm as f32 * scale;
            if clip.expand(width + pixel).intersects(Rect::from_two_pos(from, to)) {
                painter.line_segment([from, to], Stroke::new(width, color(line.element)));
            }
        }
        let caps_slot = painter.add(egui::Shape::Noop);
        let mut caps = egui::Mesh::default();
        let mut cap_points = HashSet::new();
        // epaint uses its font atlas up to this physical radius.
        let small_cap_radius = 8.0 / libm::powf(2.0, 0.25) / pixels_per_point;
        let placed = page.strokes.iter().cloned().zip(&page.sources).enumerate().map(|(index, (stroke, &source))| {
            let source = if page.unfold.is_some() || contour.is_some_and(|range| range.contains(&index)) { source } else { None };
            (stroke, source, false)
        });
        let strokes = preview.into_iter().flat_map(|preview| page.preview_strokes(preview)).chain(placed.filter(|_| preview.is_none()));
        for (stroke, source, active) in strokes {
            let width = stroke.width_mm as f32 * scale;
            let stroke_clip = clip.expand((width + pixel).max(if pointer.is_some() { 6.0 } else { 0.0 }));
            let ink = || if active || source.is_some_and(&selected) { SELECTED } else { color(stroke.element) };
            let points = match stroke.geometry {
                Geometry::Triangle { points } => {
                    let points = points.map(&point);
                    let bounds = Rect::from_two_pos(points[0], points[1]).union(Rect::from_min_max(points[2], points[2]));
                    if stroke_clip.intersects(bounds) {
                        painter.add(egui::Shape::convex_polygon(points.to_vec(), ink(), Stroke::NONE));
                    }
                    continue;
                }
                Geometry::Line { from, to } => {
                    let [from, to] = [point(from), point(to)];
                    if !stroke_clip.intersects(Rect::from_two_pos(from, to)) {
                        continue;
                    }
                    if stroke.round_caps && from == to {
                        painter.circle_filled(from, width / 2.0, ink());
                        continue;
                    }
                    vec![from, to]
                }
                Geometry::Arc { center, radius_mm, start_rad, sweep_rad } => {
                    let bounds = Rect::from_center_size(point(center), Vec2::splat(2.0 * radius_mm as f32 * scale));
                    if !stroke_clip.intersects(bounds) {
                        continue;
                    }
                    arc_points(center, radius_mm, start_rad, sweep_rad, &point)
                }
            };
            let ink = ink();
            let pen = Stroke::new(width, ink);
            if let (Some(pointer), Some(id)) = (pointer, source) {
                let near = path_distance_sq(pointer, &points);
                if near < distance {
                    pick = Some(id);
                    distance = near;
                }
            }
            if active && let [from, to] = points.as_slice() {
                painter.line_segment([*from, *to], pen);
            } else if stroke.dash_mm.is_empty() {
                if stroke.round_caps {
                    let radius = pen.width / 2.0;
                    let cap_clip = clip.expand(radius + pixel);
                    for center in [points[0], points[points.len() - 1]] {
                        if !cap_clip.contains(center) {
                            continue;
                        }
                        if radius <= small_cap_radius {
                            painter.circle_filled(center, radius, ink);
                        } else if cap_points.insert((center.x.to_bits(), center.y.to_bits(), radius.to_bits(), ink)) {
                            add_cap(&mut caps, center, radius, ink);
                        }
                    }
                }
                painter.add(egui::Shape::line(points, pen));
            } else {
                dash(painter, &points, pen, stroke.dash_mm, stroke.dash_phase_mm, scale);
            }
        }
        if !caps.is_empty() {
            caps.texture_id = cap.get_or_insert_with(|| cap_texture(painter.ctx())).id();
            painter.set(caps_slot, caps);
        }
        let mut families = BTreeMap::new();
        let placed = page.sheet.texts.iter().map(|text| (text, false));
        let texts = preview.into_iter().flat_map(|preview| page.preview_texts(preview)).chain(placed.filter(|_| preview.is_none()));
        for (text, active) in texts {
            let Ok(face) = self.fonts.resolve_style(&text.style) else { continue };
            let family = families.entry(face.hash().0).or_insert_with(|| crate::fonts::project_family(painter.ctx(), face));
            if let Some(family) = family {
                crate::fonts::paint_placed(
                    painter,
                    face,
                    family.clone(),
                    text,
                    point(text.anchor),
                    scale,
                    if active { SELECTED } else { color(text.element) },
                );
            }
        }
        pick
    }
}

// One reusable mask keeps large caps at two triangles throughout the zoom range.
const CAP_TEXTURE_SIZE: usize = 128;
const CAP_TEXTURE_RADIUS: f32 = CAP_TEXTURE_SIZE as f32 / 2.0 - 1.0;

fn cap_texture(ctx: &egui::Context) -> egui::TextureHandle {
    let mut image = egui::ColorImage::filled([CAP_TEXTURE_SIZE; 2], Color32::TRANSPARENT);
    let center = CAP_TEXTURE_SIZE as f32 / 2.0 - 0.5;
    for y in 0..CAP_TEXTURE_SIZE {
        for x in 0..CAP_TEXTURE_SIZE {
            let dx = x as f32 - center;
            let dy = y as f32 - center;
            let coverage = (CAP_TEXTURE_RADIUS + 0.5 - libm::sqrtf(dx * dx + dy * dy)).clamp(0.0, 1.0);
            image[(x, y)] = Color32::from_white_alpha((255.0 * coverage).round() as u8);
        }
    }
    ctx.load_texture("drawing contour end", image, egui::TextureOptions::LINEAR)
}

fn add_cap(mesh: &mut egui::Mesh, center: Pos2, radius: f32, ink: Color32) {
    let side = radius * CAP_TEXTURE_SIZE as f32 / CAP_TEXTURE_RADIUS;
    let uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
    mesh.add_rect_with_uv(Rect::from_center_size(center, Vec2::splat(side)), uv, ink);
}

fn dash(painter: &egui::Painter, points: &[Pos2], pen: Stroke, pattern: &[f64], phase_mm: f64, scale: f32) {
    let count = if pattern.len().is_multiple_of(2) { pattern.len() } else { 2 * pattern.len() };
    let mut phase = phase_mm;
    let mut index = 0;
    while phase >= pattern[index % pattern.len()] {
        phase -= pattern[index % pattern.len()];
        index = (index + 1) % count;
    }
    let mut remaining = (pattern[index % pattern.len()] - phase) as f32 * scale;
    for pair in points.windows(2) {
        let segment = pair[1] - pair[0];
        let length = segment.length();
        let mut at = 0.0;
        while at < length {
            let step = remaining.min(length - at);
            if index % 2 == 0 && step > 0.0 {
                painter.line_segment([pair[0] + (at / length) * segment, pair[0] + ((at + step) / length) * segment], pen);
            }
            at += step;
            remaining -= step;
            if remaining <= 0.0 {
                index = (index + 1) % count;
                remaining = pattern[index % pattern.len()] as f32 * scale;
            }
        }
    }
}

/// Samples an arc for display and hit testing.
pub(crate) fn arc_points(center: [f64; 2], radius: f64, start: f64, sweep: f64, point: impl Fn([f64; 2]) -> Pos2) -> Vec<Pos2> {
    let count = libm::ceil(sweep.abs() / std::f64::consts::TAU * 64.0).max(2.0) as u32;
    (0..=count)
        .map(|i| {
            let (sin, cos) = libm::sincos(start + sweep * f64::from(i) / f64::from(count));
            point([center[0] + radius * cos, center[1] + radius * sin])
        })
        .collect()
}

pub(crate) fn path_distance_sq(at: Pos2, path: &[Pos2]) -> f32 {
    path.windows(2)
        .map(|p| {
            let segment = p[1] - p[0];
            let length = segment.length_sq();
            let t = if length > 0.0 { ((at - p[0]).dot(segment) / length).clamp(0.0, 1.0) } else { 0.0 };
            at.distance_sq(p[0] + t * segment)
        })
        .fold(f32::INFINITY, f32::min)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standalone_relink_previews_all_sheets_before_saving() {
        use std::fs;
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/drawings/variants");
        let dir = std::env::temp_dir().join(format!("datum-ui-relink-{}", std::process::id()));
        let sheets = dir.join("sheets");
        fs::create_dir_all(&sheets).unwrap();
        let path = sheets.join("example.drawing.json");
        let moved = dir.join("moved.json");
        let wrong = sheets.join("b.json");
        fs::copy(fixtures.join("example.drawing.json"), &path).unwrap();
        fs::copy(fixtures.join("a.json"), &moved).unwrap();
        fs::copy(fixtures.join("b.json"), &wrong).unwrap();
        let original = fs::read(&path).unwrap();
        let mut session = DrawingSession::open(&path).unwrap();
        let base = session.doc().clone();
        let sources = OpenModels::default();
        let old = Path::new("a.json");
        let partial = Standalone::load(&path, &sources).unwrap();
        assert_eq!(partial.warnings.len(), 1);
        assert!(partial.warnings[old].len() >= 3);
        assert!(Replacement::prepare(&path, &base, old, &wrong, &sources).is_err());
        let mut drawing = Standalone::open(path.clone(), egui::Context::default(), OpenModels::default());
        wait_for_preview(&mut drawing);
        drawing.replacement = Some(Replacement::prepare(&path, &base, old, &moved, &sources).unwrap());
        drawing.rename_sheet(0, "renamed").unwrap();
        assert!(drawing.replacement.is_none(), "a stale preview must not overwrite the rename");
        let (_tx, rx) = std::sync::mpsc::channel();
        drawing.checking = Some(rx);
        drawing.undo().unwrap();
        assert!(drawing.checking.is_none(), "undo invalidates an in-flight replacement");
        let candidate = Replacement::prepare(&path, &base, old, &moved, &sources).unwrap();
        assert!(candidate.drawing.warnings.is_empty());
        assert_eq!(candidate.drawing.preview.pages.len(), 2);
        assert_eq!(fs::read(&path).unwrap(), original);
        fs::write(&path, b"external edit").unwrap();
        assert_eq!(candidate.save(&path, &mut session, "changed").unwrap_err(), "changed");
        assert_eq!(fs::read(&path).unwrap(), b"external edit");
        assert!(!session.is_modified() && !session.can_undo());
        fs::write(&path, original).unwrap();
        candidate.save(&path, &mut session, "changed").unwrap();
        assert!(!session.is_modified() && session.can_undo());
        assert!(Standalone::load(&path, &sources).unwrap().warnings.is_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn standalone_warns_about_missing_linked_sketch_source_and_keeps_local_fragment_editable() {
        use std::fs;
        let dir = std::env::temp_dir().join(format!("datum-ui-linked-sketch-missing-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let model = dir.join("part.json");
        let text = r#"{"format":"datum/1","features":[{"name":"outline","op":"sketch","sketch":{"points":{"o":[0,0]},"circles":{"c":{"center":"o","diameter":10}}}}]}"#;
        fs::write(&model, text).unwrap();
        let parsed = mcadr_model::parse_doc(text).unwrap();
        let id = parsed.graph(None).unwrap().nodes().iter().find(|node| node.name == "outline").unwrap().id;
        let path = dir.join("sheet.drawing.json");
        let mut session = DrawingSession::new_empty(&path).unwrap();
        let local = session.create_local_sketch().unwrap();
        session
            .edit_local_sketch(
                &local,
                serde_json::json!({"points": {"a": [0, 0], "b": [12, 0]}, "lines": {"l": {"from": "a", "to": "b"}}}).as_object().unwrap(),
            )
            .unwrap();
        session.place_local_fragment(0, &local, [100., 100.], 1.0).unwrap();
        let view = mcadr_model::drawing::SketchView::new(&path, &model, None, mcadr_model::drawing::ViewReference(id), [50., 120.], 1.0).unwrap();
        session.place_sketch_view(0, view).unwrap();
        session.save().unwrap();
        fs::remove_file(&model).unwrap();
        let line_lengths = |drawing: &LoadedDrawing| {
            let mut lengths: Vec<f64> = drawing.preview.pages[0]
                .strokes
                .iter()
                .filter_map(|stroke| match stroke.geometry {
                    mcadr_drawing::pdf::Geometry::Line { from, to } => Some(libm::hypot(to[0] - from[0], to[1] - from[1])),
                    _ => None,
                })
                .collect();
            lengths.sort_by(f64::total_cmp);
            lengths
        };
        let loaded = Standalone::load(&path, &OpenModels::default()).unwrap();
        assert_eq!(loaded.warnings.len(), 1);
        assert!(loaded.warnings[Path::new("part.json")][0].contains("sketch"));
        assert_eq!(line_lengths(&loaded), [12.0]);

        let mut reopened = DrawingSession::open(&path).unwrap();
        reopened.edit_local_sketch(&local, serde_json::json!({"points": {"b": [18, 0]}}).as_object().unwrap()).unwrap();
        reopened.save().unwrap();
        let loaded = Standalone::load(&path, &OpenModels::default()).unwrap();
        assert_eq!(line_lengths(&loaded), [18.0]);
        assert_eq!(loaded.warnings[Path::new("part.json")].len(), 1);
        fs::remove_dir_all(dir).unwrap();
    }

    fn wait_for_preview(drawing: &mut Standalone) {
        drawing.wait_preview();
        assert!(drawing.pending.is_none(), "preview did not finish");
    }

    fn run_show(drawing: &mut Standalone, ctx: &egui::Context) {
        let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(900.0, 700.0))), ..Default::default() };
        let mut output = ctx.run_ui(input, |ui| {
            drawing.show(ui, &Default::default(), &crate::i18n::I18n::of("en"), |_| None, OpenModels::default);
        });
        output.textures_delta.clear();
    }

    #[test]
    fn standalone_window_reuses_projection_geometry_for_move_and_undo() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/drawings/variants/example.drawing.json");
        let ctx = egui::Context::default();
        let mut drawing = Standalone::open(path, ctx.clone(), OpenModels::default());
        wait_for_preview(&mut drawing);
        let first = drawing.loaded.as_ref().unwrap().as_ref().unwrap().projections;
        assert!(first.0 > 0, "the first window preview computes projections");

        drawing
            .session_edit(|session| {
                session.edit(|doc| {
                    let views = doc.sheets_mut()[0]["metadata"][VIEWS_KEY].as_array_mut().unwrap();
                    let origin = views[0]["origin"].as_array_mut().unwrap();
                    origin[0] = serde_json::json!(origin[0].as_f64().unwrap() + 5.0);
                    Ok(())
                })
            })
            .unwrap();
        run_show(&mut drawing, &ctx);
        wait_for_preview(&mut drawing);
        let moved = drawing.loaded.as_ref().unwrap().as_ref().unwrap().projections;
        assert_eq!(moved.0, 0, "moving a view in the window must not re-project");
        assert!(moved.1 > 0);

        drawing.undo().unwrap();
        run_show(&mut drawing, &ctx);
        wait_for_preview(&mut drawing);
        let undone = drawing.loaded.as_ref().unwrap().as_ref().unwrap().projections;
        assert_eq!(undone.0, 0, "undo in the window must not re-project");
        assert!(undone.1 > 0);
    }

    #[test]
    fn standalone_session_edits_refresh_preview_save_undo_and_redo() {
        use std::fs;
        let dir = std::env::temp_dir().join(format!("datum-ui-standalone-session-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("standalone.drawing.json");
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/drawings/standalone.drawing.json");
        fs::copy(fixture, &path).unwrap();
        let ctx = egui::Context::default();
        let mut drawing = Standalone::open(path.clone(), ctx.clone(), OpenModels::default());
        wait_for_preview(&mut drawing);
        assert!(drawing.session().is_some());
        assert_eq!(drawing.doc().unwrap().sheets().len(), 1);
        assert!(!drawing.is_modified());
        assert_eq!(drawing.loaded.as_ref().unwrap().as_ref().unwrap().preview.pages.len(), 1);

        assert_eq!(drawing.add_sheet("ESKD", "A3").unwrap(), 1);
        assert!(drawing.is_modified() && drawing.can_undo() && !drawing.can_redo());
        run_show(&mut drawing, &ctx);
        wait_for_preview(&mut drawing);
        assert_eq!(drawing.loaded.as_ref().unwrap().as_ref().unwrap().preview.pages.len(), 2);

        drawing.rename_sheet(0, "main").unwrap();
        drawing.update_sheet_format(0, "A3", Some("landscape")).unwrap();
        run_show(&mut drawing, &ctx);
        wait_for_preview(&mut drawing);
        let page = &drawing.loaded.as_ref().unwrap().as_ref().unwrap().preview.pages[0];
        assert_eq!(page.name, "main");
        assert_eq!(page.sheet.format, "A3");
        assert!(page.sheet.size_mm[0] > page.sheet.size_mm[1]);

        let before = drawing.doc().unwrap().sheets().to_vec();
        assert!(drawing.update_sheet_format(0, "B5", None).is_err());
        assert!(drawing.rename_sheet(0, "sheet2").is_err());
        assert_eq!(drawing.doc().unwrap().sheets(), before.as_slice());
        assert!(drawing.error.as_deref().is_some_and(|error| error.contains("already exists")));

        drawing.save().unwrap();
        assert!(!drawing.is_modified());
        let saved: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved["sheets"].as_array().unwrap().len(), 2);
        assert_eq!(saved["sheets"][0]["name"], "main");

        drawing.undo().unwrap();
        assert!(drawing.is_modified() && drawing.can_redo());
        run_show(&mut drawing, &ctx);
        wait_for_preview(&mut drawing);
        assert_eq!(drawing.loaded.as_ref().unwrap().as_ref().unwrap().preview.pages[0].sheet.format, "A4");
        drawing.redo().unwrap();
        assert!(!drawing.is_modified());
        run_show(&mut drawing, &ctx);
        wait_for_preview(&mut drawing);
        let page = &drawing.loaded.as_ref().unwrap().as_ref().unwrap().preview.pages[0];
        assert_eq!(page.name, "main");
        assert_eq!(page.sheet.format, "A3");

        drawing.remove_sheet(1).unwrap();
        let only = drawing.doc().unwrap().sheets().to_vec();
        assert!(drawing.remove_sheet(0).is_err());
        assert_eq!(drawing.doc().unwrap().sheets(), only.as_slice());
        assert_eq!(only.len(), 1);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn standalone_keeps_all_sheets_on_one_canvas() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/drawings/variants/example.drawing.json");
        let drawing = Standalone::load(&path, &OpenModels::default()).unwrap();
        assert!(drawing.warnings.is_empty());
        let pages = &drawing.preview.pages;
        assert_eq!(pages.len(), 2);
        assert_eq!(pages[0].sheet.origin_x_mm, 0.0);
        assert_eq!(pages[1].sheet.origin_x_mm, pages[0].sheet.size_mm[0]);
    }

    #[test]
    fn standalone_panel_shows_only_the_canvas_and_refresh() {
        use egui_kittest::kittest::Queryable;
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/drawings/standalone.drawing.json");
        let ctx = egui::Context::default();
        let mut drawing = Standalone::open(path, ctx.clone(), OpenModels::default());
        wait_for_preview(&mut drawing);
        let mut h = egui_kittest::Harness::builder().with_size([900.0, 700.0]).build_ui_state(
            |ui, drawing: &mut Standalone| {
                drawing.show(ui, &Default::default(), &crate::i18n::I18n::of("en"), |_| None, OpenModels::default);
            },
            drawing,
        );
        h.run();
        assert!(h.query_by_label("Refresh drawing").is_some());
        assert!(h.query_by_label("standalone.drawing.json").is_some());
        for absent in ["Add sheet", "Remove sheet", "Rename", "Standard", "Format", "Orientation", "Save", "Undo", "Redo", "Views", "Dimensions"] {
            assert!(h.query_by_label(absent).is_none(), "{absent}");
        }
    }

    #[test]
    fn adding_a_sheet_after_picking_a_view_keeps_the_new_sheet_selected() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/drawings/variants/example.drawing.json");
        let ctx = egui::Context::default();
        let mut drawing = Standalone::open(path, ctx.clone(), OpenModels::default());
        wait_for_preview(&mut drawing);
        drawing.select_view(0, DimensionView::Front);
        let added = drawing.add_sheet_copy().unwrap();
        run_show(&mut drawing, &ctx);
        wait_for_preview(&mut drawing);
        run_show(&mut drawing, &ctx);
        assert_eq!(drawing.selection(), None);
        assert_eq!(drawing.selected_sheet(), added);
        drawing.remove_selected_sheet().unwrap();
        assert_eq!(drawing.doc().unwrap().sheets()[0]["name"], "part");
    }

    #[test]
    fn standalone_dimension_records_one_step_on_the_picked_sheet() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/drawings/variants/example.drawing.json");
        let ctx = egui::Context::default();
        let mut drawing = Standalone::open(path, ctx.clone(), OpenModels::default());
        wait_for_preview(&mut drawing);
        let before = drawing.doc().unwrap().sheets().to_vec();
        let mut dimension = DrawingAnnotation::deserialize(&before[1]["metadata"][METADATA_KEY][0]).unwrap();
        dimension.set_placement([24., 225.]);
        drawing.add_dimension("compare", dimension).unwrap();
        assert_eq!(drawing.selected_sheet(), 1);
        assert_eq!(drawing.selection().unwrap().1, DimensionView::Instance(1));
        assert!(drawing.is_modified());
        let after = drawing.doc().unwrap().sheets().to_vec();
        assert_eq!(after[0], before[0]);
        assert_eq!(after[1]["metadata"][METADATA_KEY].as_array().unwrap().len(), 4);
        drawing.undo().unwrap();
        assert!(!drawing.is_modified());
        assert_eq!(drawing.doc().unwrap().sheets(), before);
        drawing.redo().unwrap();
        assert_eq!(drawing.doc().unwrap().sheets(), after);
        run_show(&mut drawing, &ctx);
        wait_for_preview(&mut drawing);
        assert!(drawing.pages()[1].unresolved_dimensions.is_empty());
    }

    #[test]
    fn attached_section_detaches_only_when_moved_across_its_link_axis() {
        use std::fs;
        let dir = std::env::temp_dir().join(format!("datum-section-detach-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        fs::copy(root.join("tests/drawings/flange-drill.json"), dir.join("flange-drill.json")).unwrap();
        let mut drawing: Value = serde_json::from_str(&fs::read_to_string(root.join("tests/drawings/flange-section.drawing.json")).unwrap()).unwrap();
        let view = &mut drawing["sheets"][0]["metadata"][VIEWS_KEY][1];
        view["side"] = serde_json::json!("below");
        view["origin"] = serde_json::json!([60.0, 80.0]);
        let path = dir.join("section.drawing.json");
        fs::write(&path, serde_json::to_vec_pretty(&drawing).unwrap()).unwrap();
        let doc = DrawingDocument::open(&path).unwrap();
        let page = DrawingPreview::default().render(&doc).unwrap().pages.remove(0);
        let section_key = DimensionView::Instance(2);
        let parent_key = DimensionView::Instance(1);
        let section = page.views.iter().find(|view| view.key() == section_key).unwrap();
        assert_eq!(section.side, Some(mcadr_model::drawing::ProjectionSide::Below));
        assert!(!section.detached);
        assert_eq!(section.origin[0], page.views.iter().find(|view| view.key() == parent_key).unwrap().origin[0]);

        let horizontal = detached_for_move(&page, section_key, [1.0, 0.0], false);
        assert!(horizontal.contains(&section_key), "moving a section along its aligned axis detaches it");
        let vertical = detached_for_move(&page, section_key, [0.0, 1.0], false);
        assert!(vertical.is_empty(), "moving a section along the projection direction keeps the link");
        let moved = moved_views(&page, &BTreeSet::from([section_key]), [1.0, 0.0], &horizontal);
        let moved_section = moved.iter().find(|view| view.key() == section_key).unwrap();
        assert!(moved_section.detached);
        assert_eq!(moved_section.origin[0], section.origin[0] + 1.0);

        let parent_detach = detached_for_move(&page, parent_key, [1.0, 0.0], false);
        assert!(parent_detach.contains(&section_key), "moving the parent alone detaches the aligned section");
        assert!(detached_for_move(&page, parent_key, [1.0, 0.0], true).is_empty(), "moving the whole family keeps attachments");
        fs::remove_dir_all(dir).unwrap();
    }

    fn scaling_fixture(tag: &str) -> (PathBuf, PathBuf) {
        use std::fs;
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/drawings/variants");
        let dir = std::env::temp_dir().join(format!("datum-ui-scale-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::copy(fixtures.join("a.json"), dir.join("a.json")).unwrap();
        let example: Value = serde_json::from_str(&fs::read_to_string(fixtures.join("example.drawing.json")).unwrap()).unwrap();
        let source = example["sheets"][1]["metadata"][VIEWS_KEY][0]["source"].clone();
        let dimension = example["sheets"][1]["metadata"][METADATA_KEY][0].clone();
        let drawing = serde_json::json!({
            "format": "datum-drawing/1",
            "sheets": [{
                "name": "scale",
                "op": "drawing_sheet",
                "standard": "ESKD",
                "format": "A4",
                "properties": {"designation": "А.003", "title": "Scale", "scale": "1:1"},
                "metadata": {
                    VIEWS_KEY: [
                        {"direction": "front", "id": 1, "origin": [37.0, 211.0], "scale": 1.0, "source": source},
                        {"direction": "top", "parent": {"instance": 1}, "id": 2, "origin": [37.0, 163.0], "scale": 1.0},
                        {"direction": "left", "parent": {"instance": 1}, "id": 3, "detached": true, "origin": [150.0, 120.0], "scale": 1.0},
                        {"direction": "front", "id": 4, "origin": [120.0, 60.0], "scale": 1.0, "source": source}
                    ],
                    METADATA_KEY: [dimension],
                    TECHNICAL_REQUIREMENTS_KEY: ["keep me"]
                }
            }]
        });
        let path = dir.join("scaling.drawing.json");
        fs::write(&path, serde_json::to_string_pretty(&drawing).unwrap()).unwrap();
        (dir, path)
    }

    fn projected_centre(page: &DrawingPage, view: &mcadr_model::drawing::DrawingView) -> [f64; 2] {
        let [w, h] = page.view_projection(view).unwrap().view_size(view);
        [view.origin[0] + w / 2.0, view.origin[1] + h / 2.0]
    }

    fn view_centre(page: &DrawingPage, key: mcadr_model::drawing::dimensions::DimensionView) -> [f64; 2] {
        let view = page.views.iter().find(|view| view.key() == key).unwrap();
        projected_centre(page, view)
    }

    #[test]
    fn standalone_scaling_centres_views_undoes_and_saves_at_quarter_scale() {
        use mcadr_model::drawing::dimensions::DimensionView;
        use std::fs;
        let (dir, path) = scaling_fixture("standalone");
        let ctx = egui::Context::default();
        let mut drawing = Standalone::open(path.clone(), ctx.clone(), OpenModels::default());
        wait_for_preview(&mut drawing);
        assert!(drawing.error_text().is_none(), "{:?}", drawing.error_text());
        drawing.select_view(0, DimensionView::Instance(1));
        let keys = [DimensionView::Instance(1), DimensionView::Instance(2), DimensionView::Instance(3)];
        let initial_centres = keys.map(|key| view_centre(&drawing.pages()[0], key));
        let initial_views = drawing.pages()[0].views.clone();
        let initial_sheet = drawing.doc().unwrap().sheets()[0].clone();
        let initial_dimension = serde_json::from_value::<DrawingAnnotation>(initial_sheet["metadata"][METADATA_KEY][0].clone()).unwrap();

        drawing.scale_selected_view(4.0).unwrap();
        assert!(drawing.is_modified() && drawing.can_undo() && !drawing.can_redo());
        run_show(&mut drawing, &ctx);
        wait_for_preview(&mut drawing);
        let page = &drawing.pages()[0];
        for (key, centre) in keys.iter().zip(initial_centres) {
            let view = page.views.iter().find(|view| view.key() == *key).unwrap();
            assert_eq!(view.scale, 4.0);
            assert_eq!(projected_centre(page, view), centre);
        }
        let root = page.views.iter().find(|view| view.key() == DimensionView::Instance(1)).unwrap();
        let child = page.views.iter().find(|view| view.key() == DimensionView::Instance(2)).unwrap();
        let detached = page.views.iter().find(|view| view.key() == DimensionView::Instance(3)).unwrap();
        assert_eq!((root.id, root.parent, root.detached), (Some(1), None, false));
        assert_eq!((child.id, child.parent, child.detached), (Some(2), Some(DimensionView::Instance(1)), false));
        assert_eq!((detached.id, detached.parent, detached.detached), (Some(3), Some(DimensionView::Instance(1)), true));
        assert_eq!(root.origin[0], child.origin[0], "aligned child stays aligned with its parent");
        let unrelated = page.views.iter().find(|view| view.key() == DimensionView::Instance(4)).unwrap();
        assert_eq!(*unrelated, *initial_views.iter().find(|view| view.key() == DimensionView::Instance(4)).unwrap());
        let scaled_sheet = drawing.doc().unwrap().sheets()[0].clone();
        let raw_views = scaled_sheet["metadata"][VIEWS_KEY].as_array().unwrap();
        let initial_raw_views = initial_sheet["metadata"][VIEWS_KEY].as_array().unwrap();
        assert_eq!(raw_views[0]["source"], initial_raw_views[0]["source"]);
        assert_eq!(raw_views[1]["parent"], serde_json::json!({"instance": 1}));
        assert_eq!(raw_views[2]["detached"], serde_json::json!(true));
        assert_eq!(scaled_sheet["properties"], initial_sheet["properties"]);
        assert_eq!(scaled_sheet["metadata"][TECHNICAL_REQUIREMENTS_KEY], initial_sheet["metadata"][TECHNICAL_REQUIREMENTS_KEY]);
        let scaled_dimension = serde_json::from_value::<DrawingAnnotation>(scaled_sheet["metadata"][METADATA_KEY][0].clone()).unwrap();
        assert_eq!(
            scaled_dimension.placement(),
            initial_dimension.placement(),
            "scaling must leave the manual annotation placement in sheet millimetres"
        );

        drawing.undo().unwrap();
        assert!(!drawing.is_modified() && !drawing.can_undo() && drawing.can_redo());
        assert_eq!(drawing.doc().unwrap().sheets()[0], initial_sheet);
        run_show(&mut drawing, &ctx);
        wait_for_preview(&mut drawing);
        for (key, centre) in keys.iter().zip(initial_centres) {
            assert_eq!(view_centre(&drawing.pages()[0], *key), centre);
        }

        drawing.redo().unwrap();
        assert_eq!(drawing.doc().unwrap().sheets()[0], scaled_sheet);
        run_show(&mut drawing, &ctx);
        wait_for_preview(&mut drawing);
        for (key, centre) in keys.iter().zip(initial_centres) {
            let view = drawing.pages()[0].views.iter().find(|view| view.key() == *key).unwrap();
            assert_eq!(view.scale, 4.0);
            assert_eq!(projected_centre(&drawing.pages()[0], view), centre);
        }

        drawing.save().unwrap();
        assert!(!drawing.is_modified());
        let mut reopened = Standalone::open(path.clone(), ctx, OpenModels::default());
        wait_for_preview(&mut reopened);
        let page = &reopened.pages()[0];
        for (key, centre) in keys.iter().zip(initial_centres) {
            let view = page.views.iter().find(|view| view.key() == *key).unwrap();
            assert_eq!(view.scale, 4.0);
            assert_eq!(projected_centre(page, view), centre);
        }
        let reopened_sheet = reopened.doc().unwrap().sheets()[0].clone();
        let reopened_dimension = serde_json::from_value::<DrawingAnnotation>(reopened_sheet["metadata"][METADATA_KEY][0].clone()).unwrap();
        assert_eq!(reopened_dimension.placement(), initial_dimension.placement());
        assert_eq!(reopened_sheet["metadata"][TECHNICAL_REQUIREMENTS_KEY], serde_json::json!(["keep me"]));
        let saved: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(saved["sheets"][0]["metadata"][VIEWS_KEY][0]["scale"], serde_json::json!(4.0));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn standalone_scales_selected_view_and_its_children_in_the_session() {
        use mcadr_model::drawing::dimensions::DimensionView;
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/drawings/variants/example.drawing.json");
        let ctx = egui::Context::default();
        let mut drawing = Standalone::open(path, ctx, OpenModels::default());
        wait_for_preview(&mut drawing);
        drawing.select_view(0, DimensionView::Front);
        drawing.scale_selected_view(1.0).unwrap();
        assert!(drawing.is_modified());
        let sheet = &drawing.doc().unwrap().sheets()[0];
        let views = sheet["metadata"][VIEWS_KEY].as_array().unwrap();
        assert_eq!(views[0]["scale"], serde_json::json!(1.0));
        assert_eq!(views[0]["source"]["document"], serde_json::json!("a.json"));
        assert_eq!(views[1]["scale"], serde_json::json!(1.0));
        assert_eq!(views[0]["direction"], serde_json::json!("front"));
        drawing.undo().unwrap();
        let sheet = &drawing.doc().unwrap().sheets()[0];
        let views = sheet["metadata"][VIEWS_KEY].as_array().unwrap();
        assert_eq!(views[0]["scale"], serde_json::json!(0.5));
        assert_eq!(views[1]["scale"], serde_json::json!(0.5));
    }

    #[test]
    fn clicking_a_view_on_the_second_sheet_and_then_blank_paper() {
        use mcadr_model::drawing::dimensions::DimensionView;
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/drawings/variants/example.drawing.json");
        let loaded = Standalone::load(&path, &OpenModels::default()).unwrap();
        let ctx = egui::Context::default();
        let mut view = DrawingView::default();
        let mut frame = |click: Option<[f64; 2]>| {
            let mut input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1100., 750.))), ..Default::default() };
            if let Some(at) = click {
                let pos = view.canvas.screen(input.screen_rect.unwrap(), at);
                input.events.push(egui::Event::PointerMoved(pos));
                for pressed in [true, false] {
                    input.events.push(egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: Default::default(),
                    });
                }
            }
            let mut output = ctx.run_ui(input, |ui| {
                loaded.preview.show(ui, &mut view, &Default::default(), |_, _| false);
            });
            output.textures_delta.clear();
            (view.selected_view, view.selected_edge)
        };
        let key = DimensionView::Instance(2);
        let page = &loaded.preview.pages[1];
        let (at, edge) = page.targets[&key]
            .contour
            .clone()
            .find_map(|i| {
                let Geometry::Line { from, to } = page.strokes[i].geometry else { return None };
                ((from[0] - to[0]).abs() > 20.)
                    .then(|| ([page.sheet.origin_x_mm + f64::midpoint(from[0], to[0]), f64::midpoint(from[1], to[1])], page.sources[i].unwrap()))
            })
            .unwrap();
        assert_eq!(frame(None), (None, None));
        assert_eq!(frame(Some(at)), (Some((1, key)), Some(edge)));
        assert_eq!(frame(Some([210. + 135., 225.])), (Some((1, key)), None));
        assert_eq!(frame(Some([210. + 25., 135.])), (None, None));
    }

    #[test]
    fn preview_refreshes_after_accepting_a_standard_and_undoing_it() {
        use serde_json::json;
        let mut session = mcadr_model::Session::default();
        session.execute("add", &json!({"name":"sheet","op":"drawing_sheet","standard":"ESKD","format":"A4"})).unwrap();
        let mut snapshot = session.graph().nodes()[0].metadata[STANDARD_KEY].clone();
        snapshot["strokes_mm"]["thick"] = json!(0.99);
        session.execute("edit_metadata", &json!({"name":"sheet","target":"feature","set":{(STANDARD_KEY):snapshot}})).unwrap();
        let mut cache = Cache::default();
        let changed = |cache: &mut Cache, s: &mcadr_model::Session| {
            let preview = cache.update(s);
            !preview.as_ref().as_ref().unwrap().pages[0].standard_changes.as_ref().unwrap().is_empty()
        };
        assert!(changed(&mut cache, &session));
        session.execute("update_sheet_standard", &json!({"sheet":"sheet"})).unwrap();
        assert!(!changed(&mut cache, &session));
        session.execute("undo", &json!({})).unwrap();
        assert!(changed(&mut cache, &session));
    }

    #[test]
    fn preview_tracks_sheet_metadata_and_independent_table_parameters() {
        use serde_json::json;
        let mut session = mcadr_model::Session::default();
        session.execute("add", &json!({"name":"sheet", "op":"drawing_sheet", "standard":"ESKD","format":"A4"})).unwrap();
        let mut cache = Cache::default();
        let preview = |cache: &mut Cache, session: &mcadr_model::Session| {
            let result = cache.update(session);
            let page = &result.as_ref().as_ref().unwrap().pages[0];
            (page.technical_requirements.clone(), page.table_rows.clone())
        };
        assert_eq!(preview(&mut cache, &session), (vec![], vec![]));
        session.execute("set_technical_requirements", &json!({"sheet":"sheet","lines":["Ø12"]})).unwrap();
        assert_eq!(preview(&mut cache, &session).0, ["Ø12"]);
        session.execute("undo", &json!({})).unwrap();
        assert_eq!(preview(&mut cache, &session), (vec![], vec![]));
        session.execute("set_parameter", &json!({"name":"length","value":10})).unwrap();
        let mut data = json!({"sheet":"sheet", "table":{"source":"parameters","template":{"columns_mm":[40,40],"rows_mm":[8]}}});
        session.execute("set_sheet_table", &data).unwrap();
        assert_eq!(preview(&mut cache, &session).1[0].values, ["length", "10"]);
        session.execute("set_parameter", &json!({"name":"length","value":20})).unwrap();
        assert_eq!(preview(&mut cache, &session).1[0].values, ["length", "20"]);
        data["table"]["template"]["columns_mm"] = json!([1000]);
        assert!(session.execute("set_sheet_table", &data).is_err());
        assert_eq!(preview(&mut cache, &session).1[0].values, ["length", "20"]);
        session.execute("set_sheet_table", &json!({"sheet":"sheet","table":null})).unwrap();
        assert_eq!(preview(&mut cache, &session), (vec![], vec![]));
    }

    #[test]
    fn designed_form_and_requirements_follow_title_into_preview_and_pdf() {
        use crate::table_designer::{TableDesignerState, show_table_designer};
        use mcadr_drawing::sheet::{BorderStyle, CellBorders};
        use serde_json::json;
        let root = std::env::temp_dir().join(format!("datum-form1-{}", std::process::id()));
        let mut standard = mcadr_model::drawing::load_standard("ESKD", None).unwrap();
        standard.name = "Linked".into();
        let form = standard.title_blocks.get_mut("form1").unwrap();
        let cell = form.cells.iter_mut().find(|c| c.text == "{material}").unwrap();
        cell.text = "Лист [Б-ПН-2,0 | 08пс]".into();
        cell.borders = Some(CellBorders { top: Some(BorderStyle::Thin), right: Some(BorderStyle::Thick), ..Default::default() });
        let at = (cell.row, cell.col);
        let mut state = TableDesignerState { selected: at, anchor: at, ..Default::default() };
        let ctx = egui::Context::default();
        let input = || egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1200., 900.))), ..Default::default() };
        let mut designer = ctx.run_ui(input(), |ui| {
            show_table_designer(ui, &mut state, form, standard.strokes_mm, &crate::i18n::I18n::of("ru"));
        });
        designer.textures_delta.clear();
        assert!(form.cells.iter().any(|c| (c.row, c.col) == at && c.rich.is_some()));
        mcadr_model::library::save_drawing_settings(&json!(standard), None, Some(&root)).unwrap();
        let graph=mcadr_model::parse(&json!({"format":"datum/1","features":[
            {"name":"drawing","op":"drawing_sheet","format":"A4","standard":"Linked","metadata":{(TECHNICAL_REQUIREMENTS_KEY):["{title} ±0,2","Ø10"]}}
        ]}).to_string()).unwrap();
        let evaluation = mcadr_graph::Evaluator::default().evaluate(&graph);
        let fonts = FontStore::load_dirs(&[std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fonts")]).unwrap();
        let render = |title: &str| {
            mcadr_model::drawing::layout_graph_sheets(
                &graph,
                &evaluation,
                Some(&root),
                &std::collections::BTreeMap::from([("title".into(), title.into())]),
                &fonts,
            )
            .unwrap()
        };
        let old = render("Крышка");
        let pages = render("Плита");
        assert_ne!(old[0].sheet.hash, pages[0].sheet.hash);
        let sheet = &pages[0].sheet;
        for text in ["Б-ПН-2,0", "08пс", "1 Плита ±0,2", "2 Ø10"] {
            assert!(sheet.texts.iter().any(|t| t.text == text), "{text}");
        }
        let pdf = mcadr_drawing::pdf::export(&[mcadr_drawing::pdf::Page { sheet, strokes: &pages[0].strokes }], &fonts).unwrap();
        assert!(pdf.starts_with(b"%PDF-"));
        let preview = Preview { pages, fonts };
        let mut view = DrawingView::default();
        let mut output = ctx.run_ui(input(), |ui| {
            preview.show(ui, &mut view, &Default::default(), |_, _| false);
        });
        output.textures_delta.clear();
        assert!(!output.shapes.is_empty());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn personal_dimension_colors_leave_inherited_sheet_and_pdf_unchanged() {
        use mcadr_drawing::sheet::{DimensionArrow, DrawingElement as El, LayerStyle};
        use mcadr_model::drawing::{edited_standard, load_standard, resolve_standard};
        use serde_json::json;

        let eskd = load_standard("ESKD", None).unwrap();
        let mut company = eskd.clone();
        company.name = "Company".into();
        company.layers.get_mut("Размеры").unwrap().color = "#0000ff".into();
        company.layers.insert("Размерный текст".into(), LayerStyle { color: "#ff0000".into(), line_type: "solid".into(), width_mm: 0.35 });
        company.layer_assignments.dimension_text = "Размерный текст".into();
        let parent = edited_standard(&json!(eskd), company).unwrap();
        let mut department = resolve_standard(&parent).unwrap();
        department.name = "Department".into();
        department.layers.get_mut("Размеры").unwrap().width_mm = 0.51;
        department.dimensions.arrow = DimensionArrow::OutlineTriangle;
        department.layer_assignments.extension_line = "Тонкие".into();
        let child = edited_standard(&parent, department).unwrap();
        let mut model: serde_json::Value = serde_json::from_str(include_str!("../../../examples/sheet_drawing_a4.json")).unwrap();
        model["features"][5]["standard"] = json!("Department");
        model["features"][5]["metadata"][STANDARD_KEY] = json!(resolve_standard(&child).unwrap());
        let graph = mcadr_model::parse(&model.to_string()).unwrap();
        let evaluation = mcadr_graph::Evaluator::default().evaluate(&graph);
        let fonts = FontStore::load_dirs(&[std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fonts")]).unwrap();
        let pages = mcadr_model::drawing::layout_graph_sheets(&graph, &evaluation, None, &BTreeMap::new(), &fonts).unwrap();
        let preview = Preview { pages, fonts };
        let page = &preview.pages[1];
        for element in [El::DimensionLine, El::DimensionArrow] {
            assert_eq!(page.sheet.color(element), [0, 0, 255]);
            assert!(page.strokes.iter().any(|s| s.element == element && s.width_mm == 0.51));
        }
        assert!(page.strokes.iter().any(|s| s.element == El::ExtensionLine && page.sheet.color(s.element) == [0; 3]));
        assert!(page.sheet.texts.iter().any(|t| t.element == El::DimensionText && page.sheet.color(t.element) == [255, 0, 0]));
        let export =
            || mcadr_drawing::pdf::export(&[mcadr_drawing::pdf::Page { sheet: &page.sheet, strokes: &page.strokes }], &preview.fonts).unwrap();
        let original = export();
        let colors = BTreeMap::from([("dimension_line".into(), [0, 255, 0])]);
        let ctx = egui::Context::default();
        let mut view = DrawingView::default();
        let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1200., 900.))), ..Default::default() };
        let mut output = ctx.run_ui(input, |ui| {
            preview.show(ui, &mut view, &colors, |_, _| false);
        });
        output.textures_delta.clear();
        for expected in [Color32::GREEN, Color32::BLUE] {
            assert!(
                output
                    .shapes
                    .iter()
                    .any(|shape| matches!(&shape.shape, egui::Shape::Path(path) if path.stroke.color == egui::epaint::ColorMode::Solid(expected))),
                "{expected:?}"
            );
        }
        assert_eq!(original, export());
    }

    #[test]
    fn paints_both_a4_sheets_side_by_side_in_one_frame() {
        let graph = mcadr_model::parse(include_str!("../../../examples/sheet_drawing_a4.json")).unwrap();
        let evaluation = mcadr_graph::Evaluator::default().evaluate(&graph);
        let fonts = FontStore::load_dirs(&[std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fonts")]).unwrap();
        let pages = mcadr_model::drawing::layout_graph_sheets(&graph, &evaluation, None, &BTreeMap::new(), &fonts).unwrap();
        let preview = Preview { pages, fonts };
        let context = egui::Context::default();
        let mut view = DrawingView::default();
        let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1000.0, 600.0))), ..Default::default() };
        let mut output = context.run_ui(input, |ui| {
            preview.show(ui, &mut view, &Default::default(), |_, _| false);
        });
        output.textures_delta.clear();
        let papers: Vec<_> = output
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::Shape::Rect(rect) if rect.fill == Color32::WHITE => Some(rect.rect),
                _ => None,
            })
            .collect();
        let [views, unfold] = papers.as_slice() else { panic!("expected two visible sheets") };
        assert_eq!(views.right(), unfold.left());
        assert_eq!(views.bottom(), unfold.bottom());
        assert!((views.width() - unfold.width()).abs() < 0.001);
    }
    #[test]
    fn tree_translates_non_linear_dimensions_and_inclined_views() {
        let lang = crate::i18n::I18n::of("ru");
        let metadata = serde_json::json!({(METADATA_KEY): [{
            "view": {"instance": 2}, "diameter_target": "circle", "fraction": 0.5, "placement": [10,20]
        }]});
        assert_eq!(dimension_lines(Some(&metadata), &lang).unwrap(), ["1: Диаметр (#2)"]);
        let view = serde_json::json!({"id": 2, "parent": "front",
            "direction":{"inclined":{"x_axis":[1,0,0],"normal":[0,0,1]}}});
        let entries = metadata_layout(&[view], &lang);
        assert!(entries[0].label.starts_with("Наклонный вид #2"));
        assert!(entries[0].label.ends_with("СПЕРЕДИ"));
    }

    #[test]
    fn standalone_tree_lists_sheets_views_and_layout_and_selects_sheet_and_view() {
        use egui_kittest::kittest::Queryable;
        use mcadr_model::drawing::dimensions::DimensionView;
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/drawings/variants/example.drawing.json");
        let ctx = egui::Context::default();
        let mut drawing = Standalone::open(path, ctx, OpenModels::default());
        wait_for_preview(&mut drawing);
        let lang = crate::i18n::I18n::of("en");
        let mut h = egui_kittest::Harness::builder()
            .with_size([420.0, 900.0])
            .build_ui_state(|ui, drawing: &mut Standalone| drawing.show_tree(ui, &lang), drawing);
        h.run();
        for label in [
            "part — ESKD A4",
            "compare — ESKD A4",
            "FRONT · source a.json [02]",
            "TOP · parent FRONT",
            "FRONT #1 · source a.json [01]",
            "FRONT #2 · source a.json [02]",
            "TOP #3 · parent #1",
            "TOP #4 · parent #2",
            "TOP #5 · source b.json",
            "Dimensions: 3",
            "Technical requirements: 2",
        ] {
            assert!(h.query_by_label(label).is_some(), "{label}");
        }
        assert!(h.query_by_label_contains("1: Vertical dimension").is_some());
        assert!(h.query_by_label("Слева — А.003-01, справа — А.003-02.").is_some());
        let sheet = h.get_by_label("part — ESKD A4").rect();
        let front = h.get_by_label("FRONT · source a.json [02]").rect();
        let top = h.get_by_label("TOP · parent FRONT").rect();
        assert!(front.left() > sheet.left(), "views are indented under the sheet");
        assert!(top.left() > front.left(), "a child view is indented under its parent");

        h.get_by_label_contains("FRONT #2").click();
        h.run();
        assert_eq!(h.state().selection(), Some((1, DimensionView::Instance(2))));
        assert_eq!(h.state().selected_sheet(), 1);
        h.get_by_label("part — ESKD A4").click();
        h.run();
        assert_eq!(h.state().selection(), None);
        assert_eq!(h.state().selected_sheet(), 0);
        h.get_by_label_contains("TOP #3").click();
        h.run();
        assert_eq!(h.state().selection(), Some((1, DimensionView::Instance(3))));
        assert_eq!(h.state().selected_sheet(), 1);
        h.get_by_label("Remove sheet").click();
        h.run();
        assert_eq!(h.state().doc().unwrap().sheets().len(), 1);
        assert_eq!(h.state().selected_sheet(), 0);
        assert!(h.state().selection().is_none(), "removing the sheet clears the selected view");
    }

    #[test]
    fn standalone_tree_edits_sheets_rename_and_undo_and_keeps_errors() {
        use egui_kittest::kittest::{NodeT, Queryable};
        use std::fs;
        let dir = std::env::temp_dir().join(format!("datum-ui-tree-edits-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("standalone.drawing.json");
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/drawings/standalone.drawing.json");
        fs::copy(fixture, &path).unwrap();
        let ctx = egui::Context::default();
        let mut drawing = Standalone::open(path, ctx, OpenModels::default());
        wait_for_preview(&mut drawing);
        let lang = crate::i18n::I18n::of("en");
        let mut h = egui_kittest::Harness::builder()
            .with_size([420.0, 900.0])
            .build_ui_state(|ui, drawing: &mut Standalone| drawing.show_tree(ui, &lang), drawing);
        h.run();
        assert!(h.get_by_label("Remove sheet").accesskit_node().is_disabled());
        h.get_by_label("Add sheet").click();
        h.run();
        assert_eq!(h.state().doc().unwrap().sheets().len(), 2);
        assert_eq!(h.state().selected_sheet(), 1);
        assert!(h.state().is_modified());
        assert_eq!(h.state().doc().unwrap().sheets()[1]["standard"], serde_json::json!("ESKD"));
        assert_eq!(h.state().doc().unwrap().sheets()[1]["format"], serde_json::json!("A4"));
        assert!(!h.get_by_label("Remove sheet").accesskit_node().is_disabled());
        h.get_by_label("Remove sheet").click();
        h.run();
        assert_eq!(h.state().doc().unwrap().sheets().len(), 1);
        assert_eq!(h.state().selected_sheet(), 0);
        assert!(h.state().selection().is_none());
        assert!(h.get_by_label("Remove sheet").accesskit_node().is_disabled());

        h.get_by_label("Rename").click();
        h.run();
        assert!(matches!(h.state().rename, Some((0, ref text)) if text == "sheet"));
        h.state_mut().rename = Some((0, "main".into()));
        h.run();
        h.get_by_label("Rename").click();
        h.run();
        assert_eq!(h.state().doc().unwrap().sheets()[0]["name"], serde_json::json!("main"));
        assert!(h.state().rename.is_none());
        assert!(h.state().is_modified());

        h.state_mut().rename = Some((0, String::new()));
        h.run();
        h.get_by_label("Rename").click();
        h.run();
        assert_eq!(h.state().doc().unwrap().sheets()[0]["name"], serde_json::json!("main"));
        assert!(h.state().error.as_deref().is_some_and(|error| error.contains("empty")));
        assert!(h.state().rename.is_some(), "the failed rename keeps the field");
        assert!(h.query_by_label_contains("sheet name cannot be empty").is_some());
        assert!(h.query_by_role(egui::accesskit::Role::TextInput).is_some());

        h.state_mut().rename = Some((0, "other".into()));
        h.run();
        h.key_press(egui::Key::Escape);
        h.run();
        assert!(h.state().rename.is_none());
        assert_eq!(h.state().doc().unwrap().sheets()[0]["name"], serde_json::json!("main"));

        h.get_by_label("Add sheet").click();
        h.run();
        assert_eq!(h.state().selected_sheet(), 1);
        h.state_mut().rename = Some((1, "temporary".into()));
        h.run();
        h.state_mut().undo().unwrap();
        h.run();
        assert_eq!(h.state().doc().unwrap().sheets().len(), 1);
        assert!(h.state().selected_sheet() < h.state().doc().unwrap().sheets().len());
        assert!(h.state().rename.is_none());
        h.state_mut().redo().unwrap();
        h.run();
        assert_eq!(h.state().doc().unwrap().sheets().len(), 2);
        assert!(h.state().selected_sheet() < h.state().doc().unwrap().sheets().len());
        assert!(h.state().rename.is_none());
        drop(h);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn standalone_refresh_rereads_and_keeps_view_and_clamps_state() {
        use std::fs;
        let dir = std::env::temp_dir().join(format!("datum-ui-refresh-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("standalone.drawing.json");
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/drawings/standalone.drawing.json");
        fs::copy(fixture, &path).unwrap();
        let ctx = egui::Context::default();
        let mut drawing = Standalone::open(path.clone(), ctx.clone(), OpenModels::default());
        wait_for_preview(&mut drawing);
        drawing.view.scale = Some(1.0);
        drawing.selected_sheet = 4;
        drawing.rename = Some((0, "lost".into()));
        let mut saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        saved["sheets"][0]["format"] = serde_json::json!("A3");
        fs::write(&path, serde_json::to_vec_pretty(&saved).unwrap()).unwrap();
        drawing.refresh(&ctx, &crate::i18n::I18n::of("en"), OpenModels::default());
        wait_for_preview(&mut drawing);
        assert_eq!(drawing.doc().unwrap().sheets()[0]["format"], serde_json::json!("A3"));
        assert_eq!(drawing.view_scale(), Some(1.0));
        assert_eq!(drawing.selected_sheet(), 0);
        assert!(drawing.rename.is_none());
        assert!(!drawing.is_modified());
        fs::remove_dir_all(dir).unwrap();
    }
}
