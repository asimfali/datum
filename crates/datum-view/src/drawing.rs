//! Paper preview of the same laid-out drawing exported to PDF.

use datum_model::drawing::{DrawingDocument, DrawingPreview, DrawingSession, VIEWS_KEY};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use datum_brep::TopoId;
use datum_drawing::font::FontStore;
use datum_drawing::pdf::Geometry;
use datum_model::drawing::dimensions::{DimensionView, DrawingAnnotation, METADATA_KEY, TECHNICAL_REQUIREMENTS_KEY};
use datum_model::drawing::{DimensionOverlay, DrawingPage, STANDARD_KEY, TABLE_KEY};
use egui::{Color32, Pos2, Rect, Stroke, Vec2};

use crate::app::OpenModels;
use crate::canvas::Canvas;

mod dimensions;
mod placement;
use dimensions::DimensionTool;
pub(crate) use placement::{Control, DirectionPick};

use datum_drawing::sheet::LayerAssignments;
pub(crate) const SELECTED: Color32 = Color32::from_rgb(225, 106, 32);

pub type PreviewResult = Arc<Result<Preview, String>>;

#[derive(Default)]
pub struct Cache {
    values: Vec<(TopoId, Option<datum_graph::ValueRef>, [Option<serde_json::Value>; 4])>,
    preview: Option<PreviewResult>,
}

impl Cache {
    pub fn update(&mut self, session: &datum_model::Session) -> PreviewResult {
        let nodes = session.graph().nodes();
        // A linked source can depend on features and parameters outside the sheet's inputs.
        // Rebuild on worker updates, keeping the resulting preview for all UI frames.
        if nodes.iter().any(|n| matches!(n.op, datum_ops::Op::DrawingSheet { .. }) && n.metadata.contains_key(TABLE_KEY)) {
            self.preview = None;
            self.values.clear();
            return Arc::new(Preview::new(session));
        }
        let evaluated = &session.evaluation().results;
        let values: Vec<_> = nodes
            .iter()
            .enumerate()
            .filter(|(_, node)| matches!(node.op, datum_ops::Op::DrawingSheet { .. } | datum_ops::Op::Plane { .. }))
            .flat_map(|(index, node)| std::iter::once(index).chain(node.inputs.iter().map(|&input| input as usize)))
            .map(|index| {
                (
                    nodes[index].id,
                    evaluated[index].as_ref().ok().cloned(),
                    [METADATA_KEY, TECHNICAL_REQUIREMENTS_KEY, STANDARD_KEY, datum_model::drawing::VIEWS_KEY]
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

#[derive(Default)]
pub(crate) struct DrawingView {
    canvas: Canvas,
    selected_edge: Option<TopoId>,
    selected_view: Option<(usize, datum_model::drawing::dimensions::DimensionView)>,
    cap_texture: Option<egui::TextureHandle>,
    dimension: Option<DimensionTool>,
    placement: Option<placement::Tool>,
    pub(crate) repair: Option<(String, DrawingAnnotation)>,
    /// The scale chosen for new views; `None` lets the sheet's blank pick one.
    pub(crate) scale: Option<f64>,
}

pub(crate) enum DrawingAction<'a> {
    Views(&'a DrawingPage, Vec<datum_model::drawing::DrawingView>),
    Select(&'a DrawingPage, TopoId),
    AddDimension(&'a DrawingPage, DrawingAnnotation),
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
    render_needed: bool,
    pub(crate) isolation: Option<crate::app::Isolation>,
}

struct LoadedDrawing {
    preview: Preview,
    warnings: BTreeMap<PathBuf, Vec<String>>,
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
    fn from_result(doc: &DrawingDocument, result: datum_model::drawing::PreviewResult) -> Result<Self, String> {
        let mut warnings = BTreeMap::<PathBuf, Vec<String>>::new();
        for ((sheet, view), error) in result.unavailable {
            let index = doc.sheets().iter().position(|s| s["name"] == sheet).ok_or("unknown sheet")?;
            let source = doc.view_source(index, view)?.ok_or("missing source")?;
            warnings.entry(source.document).or_default().push(format!("{sheet} · {view:?} — {error}"));
        }
        Ok(Self { preview: Preview { pages: result.pages, fonts: result.fonts }, warnings })
    }
}

fn metadata_view_key(view: &serde_json::Value) -> Option<DimensionView> {
    if let Some(id) = view.get("id").and_then(serde_json::Value::as_u64) {
        return u32::try_from(id).ok().map(DimensionView::Instance);
    }
    match view.get("direction").and_then(serde_json::Value::as_str) {
        Some("front") => Some(DimensionView::Front),
        Some("top") => Some(DimensionView::Top),
        Some("left") => Some(DimensionView::Left),
        _ => None,
    }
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

/// `view` and every view linked to it through `parent`, transitively, all at `scale`. Origins stay
/// where they are: a view is pinned to the lower left of its bounds.
pub(crate) fn scaled_views(page: &DrawingPage, view: DimensionView, scale: f64) -> Vec<datum_model::drawing::DrawingView> {
    let linked = linked_view_keys(page, view);
    let mut views = page.views.clone();
    for view in &mut views {
        if linked.contains(&view.key()) {
            view.scale = scale;
        }
    }
    views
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
            render_needed: false,
            isolation: None,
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

    fn render_doc(doc: &DrawingDocument, sources: &OpenModels) -> Result<LoadedDrawing, String> {
        let result = DrawingPreview::default().render_with(doc, &|path| sources.lookup(path))?;
        LoadedDrawing::from_result(doc, result)
    }

    #[cfg(test)]
    fn load(path: &std::path::Path, sources: &OpenModels) -> Result<LoadedDrawing, String> {
        let doc = DrawingDocument::open(path)?;
        Self::render_doc(&doc, sources)
    }

    fn start_render(&mut self, ctx: egui::Context, sources: OpenModels) {
        let Some(session) = &self.session else { return };
        let doc = session.doc().clone();
        let (tx, pending) = std::sync::mpsc::channel();
        self.pending = Some(pending);
        self.render_needed = false;
        std::thread::spawn(move || {
            let _ = tx.send(Self::render_doc(&doc, &sources));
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
            self.loaded = Some(match outcome {
                Ok(result) => result,
                Err(error) => Err(error.to_string()),
            });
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
        let result = match self.session.as_mut() {
            Some(session) => session.undo(),
            None => Err("the drawing is not open".into()),
        };
        match &result {
            Ok(()) => {
                self.render_needed = true;
                self.error = None;
            }
            Err(error) => self.error = Some(error.clone()),
        }
        result
    }

    pub(crate) fn redo(&mut self) -> Result<(), String> {
        let result = match self.session.as_mut() {
            Some(session) => session.redo(),
            None => Err("the drawing is not open".into()),
        };
        match &result {
            Ok(()) => {
                self.render_needed = true;
                self.error = None;
            }
            Err(error) => self.error = Some(error.clone()),
        }
        result
    }

    fn session_edit<R>(&mut self, edit: impl FnOnce(&mut DrawingSession) -> Result<R, String>) -> Result<R, String> {
        let result = match self.session.as_mut() {
            Some(session) => edit(session),
            None => Err("the drawing is not open".into()),
        };
        match &result {
            Ok(_) => {
                self.render_needed = true;
                self.error = None;
            }
            Err(error) => self.error = Some(error.clone()),
        }
        result
    }

    #[allow(dead_code)]
    pub(crate) fn add_sheet(&mut self, standard: &str, format: &str) -> Result<usize, String> {
        self.session_edit(|session| session.add_sheet(standard, format))
    }

    #[allow(dead_code)]
    pub(crate) fn remove_sheet(&mut self, index: usize) -> Result<(), String> {
        self.session_edit(|session| session.remove_sheet(index))
    }

    #[allow(dead_code)]
    pub(crate) fn rename_sheet(&mut self, index: usize, name: &str) -> Result<(), String> {
        self.session_edit(|session| session.rename_sheet(index, name))
    }

    pub(crate) fn update_sheet_format(&mut self, index: usize, format: &str, orientation: Option<&str>) -> Result<(), String> {
        self.session_edit(|session| session.update_sheet_format(index, format, orientation))
    }

    #[allow(dead_code)]
    pub(crate) fn update_sheet_standard(&mut self, index: usize, standard: &str) -> Result<(), String> {
        self.session_edit(|session| session.update_sheet_standard(index, standard))
    }

    pub(crate) fn pages(&self) -> &[DrawingPage] {
        self.current().map_or(&[], |drawing| drawing.preview.pages.as_slice())
    }

    pub(crate) fn selected_view(&self) -> Option<(&DrawingPage, datum_model::drawing::DrawingView)> {
        let (index, key) = self.selection()?;
        let page = self.current()?.preview.pages.get(index)?;
        let view = page.views.iter().find(|view| view.key() == key)?;
        Some((page, *view))
    }

    pub(crate) fn view_scale(&self) -> Option<f64> {
        self.view.scale
    }

    pub(crate) fn set_view_scale(&mut self, scale: Option<f64>) {
        self.view.scale = scale;
    }

    pub(crate) fn scale_selected_view(&mut self, scale: f64) -> Result<(), String> {
        let Some((page, view)) = self.selected_view() else { return Err("no drawing view selected".into()) };
        let linked = linked_view_keys(page, view.key());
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
                    if metadata_view_key(entry).is_some_and(|key| linked.contains(&key))
                        && let Some(object) = entry.as_object_mut()
                    {
                        object.insert("scale".into(), serde_json::json!(scale));
                    }
                }
                Ok(())
            })
        })
    }

    #[cfg(test)]
    pub(crate) fn select_view(&mut self, index: usize, key: DimensionView) {
        self.view.selected_view = Some((index, key));
    }

    pub(crate) fn clear_selection(&mut self) {
        self.view.selected_view = None;
        self.view.selected_edge = None;
        self.isolation = None;
    }

    pub(crate) fn selection(&self) -> Option<(usize, datum_model::drawing::dimensions::DimensionView)> {
        self.view.selected_view
    }

    pub(crate) fn selected_edge(&self) -> Option<TopoId> {
        self.view.selected_edge
    }

    pub(crate) fn target(&self) -> Option<&datum_model::drawing::ViewTarget> {
        let (index, key) = self.selection()?;
        self.current()?.preview.pages.get(index)?.targets.get(&key)
    }

    fn current(&self) -> Option<&LoadedDrawing> {
        self.replacement.as_ref().map(|r| &r.drawing).or_else(|| self.loaded.as_ref()?.as_ref().ok())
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
                }
                Ok(Err(error)) => self.error = Some(error),
                Err(error) => self.error = Some(error.to_string()),
            }
            self.checking = None;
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
                return;
            }
        }
        let reload = ui
            .horizontal(|ui| {
                let clicked = ui.button(lang.t("drawing-reload", "Refresh drawing")).clicked();
                ui.label(self.path.file_name().unwrap_or_default().to_string_lossy()).on_hover_text(self.path.display().to_string());
                clicked
            })
            .inner;
        if reload {
            let cancel = self.is_modified()
                && rfd::MessageDialog::new()
                    .set_title("Datum")
                    .set_description(lang.t("drawing-reload-unsaved", "The drawing has unsaved changes. Reload and discard them?"))
                    .set_buttons(rfd::MessageButtons::YesNo)
                    .show()
                    != rfd::MessageDialogResult::Yes;
            if !cancel {
                let mut next = Self::open(self.path.clone(), ui.ctx().clone(), sources());
                self.clear_selection();
                next.view = std::mem::take(&mut self.view);
                *self = next;
                return;
            }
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
            && let Some(file) = pick(self.path.parent().map(Path::to_path_buf))
            && let Some(base) = self.doc().cloned()
        {
            let (tx, rx) = std::sync::mpsc::channel();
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
                drawing.preview.show(ui, &mut self.view, colors, |_, _| false);
            }
            Some(Err(error)) => {
                ui.colored_label(ui.visuals().error_fg_color, error);
            }
            None => {
                ui.spinner();
            }
        }
        if self.render_needed && self.session.is_some() {
            self.start_render(ui.ctx().clone(), sources());
        }
    }
}

impl Preview {
    pub fn new(session: &datum_model::Session) -> Result<Self, String> {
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
        if !view.canvas.adjusted || view.dimension.is_none() && response.double_clicked() {
            view.canvas.fit(size, rect);
        }
        let fit = view.canvas.fit_scale;
        view.canvas.navigate(ui, &response, fit / 16.0..=fit * 32.0);
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 0.0, ui.visuals().extreme_bg_color);
        let pointer =
            (response.clicked() && (view.dimension.is_some() || !response.double_clicked())).then(|| response.interact_pointer_pos()).flatten();
        if response.clicked() {
            view.selected_view = None;
            view.selected_edge = None;
            ui.ctx().request_repaint();
        }
        let hover = response.hover_pos();
        let mut pick = None;
        for (index, page) in self.pages.iter().enumerate() {
            let point = |[x, y]: [f64; 2]| view.canvas.screen(rect, [x + page.sheet.origin_x_mm, y]);
            let paper = Rect::from_two_pos(point([0.0, 0.0]), point(page.sheet.size_mm));
            if !painter.clip_rect().intersects(paper) {
                continue;
            }
            let pixel = ui.pixels_per_point().recip();
            painter.rect(paper, 0.0, Color32::WHITE, Stroke::new(pixel, Color32::from_gray(128)), egui::StrokeKind::Inside);
            let painter = painter.with_clip_rect(paper);
            let pointer = pointer.filter(|&at| paper.contains(at));
            let scale = view.canvas.scale as f32;
            let select_pointer = pointer.filter(|_| view.dimension.is_none() && view.placement.is_none());
            if !page.targets.is_empty() {
                let bounds = |v: &datum_model::drawing::DrawingView| {
                    let [x, y] = v.origin;
                    let [w, h] = page.targets.get(&v.key())?.size;
                    Some(Rect::from_two_pos(point([x, y]), point([x + w, y + h])))
                };
                if let Some(at) = select_pointer {
                    let mut hits = page.views.iter().filter(|v| bounds(v).is_some_and(|rect| rect.expand(3.).contains(at)));
                    if let Some(v) = hits.next()
                        && hits.next().is_none()
                    {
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
            if let Some(tool) = &mut view.placement {
                let local = |at| view.canvas.local(rect, at, [page.sheet.origin_x_mm, 0.0]);
                if let Some(views) = tool.show(page, &painter, point, hover.filter(|&p| paper.contains(p)).map(local), pointer.map(local)) {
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
        let color = |element| {
            let [r, g, b] = screen_colors.get(LayerAssignments::field_key(element)).copied().unwrap_or_else(|| page.sheet.color(element));
            Color32::from_rgb(r, g, b)
        };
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
        let placed = page.strokes.iter().copied().zip(&page.sources).enumerate().map(|(index, (stroke, &source))| {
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
    fn standalone_scales_selected_view_and_its_children_in_the_session() {
        use datum_model::drawing::dimensions::DimensionView;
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
        use datum_model::drawing::dimensions::DimensionView;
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
        let mut session = datum_model::Session::default();
        session.execute("add", &json!({"name":"sheet","op":"drawing_sheet","standard":"ESKD","format":"A4"})).unwrap();
        let mut snapshot = session.graph().nodes()[0].metadata[STANDARD_KEY].clone();
        snapshot["strokes_mm"]["thick"] = json!(0.99);
        session.execute("edit_metadata", &json!({"name":"sheet","target":"feature","set":{(STANDARD_KEY):snapshot}})).unwrap();
        let mut cache = Cache::default();
        let changed = |cache: &mut Cache, s: &datum_model::Session| {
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
        let mut session = datum_model::Session::default();
        session.execute("add", &json!({"name":"sheet", "op":"drawing_sheet", "standard":"ESKD","format":"A4"})).unwrap();
        let mut cache = Cache::default();
        let preview = |cache: &mut Cache, session: &datum_model::Session| {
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
        use datum_drawing::sheet::{BorderStyle, CellBorders};
        use serde_json::json;
        let root = std::env::temp_dir().join(format!("datum-form1-{}", std::process::id()));
        let mut standard = datum_model::drawing::load_standard("ESKD", None).unwrap();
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
        datum_model::library::save_drawing_settings(&json!(standard), None, Some(&root)).unwrap();
        let graph=datum_model::parse(&json!({"format":"datum/1","features":[
            {"name":"drawing","op":"drawing_sheet","format":"A4","standard":"Linked","metadata":{(TECHNICAL_REQUIREMENTS_KEY):["{title} ±0,2","Ø10"]}}
        ]}).to_string()).unwrap();
        let evaluation = datum_graph::Evaluator::default().evaluate(&graph);
        let fonts = FontStore::load_dirs(&[std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fonts")]).unwrap();
        let render = |title: &str| {
            datum_model::drawing::layout_graph_sheets(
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
        let pdf = datum_drawing::pdf::export(&[datum_drawing::pdf::Page { sheet, strokes: &pages[0].strokes }], &fonts).unwrap();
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
        use datum_drawing::sheet::{DimensionArrow, DrawingElement as El, LayerStyle};
        use datum_model::drawing::{edited_standard, load_standard, resolve_standard};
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
        let graph = datum_model::parse(&model.to_string()).unwrap();
        let evaluation = datum_graph::Evaluator::default().evaluate(&graph);
        let fonts = FontStore::load_dirs(&[std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fonts")]).unwrap();
        let pages = datum_model::drawing::layout_graph_sheets(&graph, &evaluation, None, &BTreeMap::new(), &fonts).unwrap();
        let preview = Preview { pages, fonts };
        let page = &preview.pages[1];
        for element in [El::DimensionLine, El::DimensionArrow] {
            assert_eq!(page.sheet.color(element), [0, 0, 255]);
            assert!(page.strokes.iter().any(|s| s.element == element && s.width_mm == 0.51));
        }
        assert!(page.strokes.iter().any(|s| s.element == El::ExtensionLine && page.sheet.color(s.element) == [0; 3]));
        assert!(page.sheet.texts.iter().any(|t| t.element == El::DimensionText && page.sheet.color(t.element) == [255, 0, 0]));
        let export =
            || datum_drawing::pdf::export(&[datum_drawing::pdf::Page { sheet: &page.sheet, strokes: &page.strokes }], &preview.fonts).unwrap();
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
        let graph = datum_model::parse(include_str!("../../../examples/sheet_drawing_a4.json")).unwrap();
        let evaluation = datum_graph::Evaluator::default().evaluate(&graph);
        let fonts = FontStore::load_dirs(&[std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fonts")]).unwrap();
        let pages = datum_model::drawing::layout_graph_sheets(&graph, &evaluation, None, &BTreeMap::new(), &fonts).unwrap();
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
}
