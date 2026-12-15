//! Paper preview of the same laid-out drawing exported to PDF.

use datum_model::drawing::{DrawingDocument, DrawingPreview, DrawingSession, VIEWS_KEY};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use datum_brep::TopoId;
use datum_drawing::font::FontStore;
use datum_drawing::pdf::Geometry;
use datum_model::drawing::dimensions::{DrawingAnnotation, METADATA_KEY, TECHNICAL_REQUIREMENTS_KEY};
use datum_model::drawing::{DimensionOverlay, DrawingPage, STANDARD_KEY, TABLE_KEY};
use egui::{Color32, Pos2, Rect, Stroke, Vec2};
use serde_json::Value;

use crate::app::OpenModels;
use crate::canvas::Canvas;

mod dimensions;
mod placement;
use dimensions::DimensionTool;
pub(crate) use placement::{Control, DirectionPick};

use datum_drawing::sheet::{LayerAssignments, Orientation};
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
    selected_sheet: usize,
    rename: Option<(usize, String)>,
    render_needed: bool,
    project_root: Option<PathBuf>,
    tree: Option<Vec<SheetRow>>,
    tree_lang: String,
    standards: Option<Vec<String>>,
    formats: Option<Vec<String>>,
    standards_popup_open: bool,
    formats_popup_open: bool,
    #[cfg(test)]
    tree_builds: usize,
    #[cfg(test)]
    standards_loads: usize,
    #[cfg(test)]
    formats_loads: usize,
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

#[derive(Clone, Debug)]
struct SheetRow {
    name: String,
    standard: String,
    format: String,
    orientation: String,
    views: Vec<String>,
    dimensions: Vec<String>,
}

fn sheet_rows(doc: &DrawingDocument, lang: &crate::i18n::I18n) -> Vec<SheetRow> {
    doc.sheets()
        .iter()
        .enumerate()
        .map(|(index, sheet)| {
            let metadata = sheet.get("metadata");
            let views = metadata
                .and_then(|m| m.get(VIEWS_KEY))
                .and_then(Value::as_array)
                .map(|views| {
                    views
                        .iter()
                        .map(|view| {
                            let direction = view.get("direction").and_then(Value::as_str).unwrap_or("?");
                            let mut label = match view.get("id").and_then(Value::as_u64) {
                                Some(id) => format!("{direction} #{id}"),
                                None => direction.to_string(),
                            };
                            let detail = if let Some(parent) = view.get("parent").filter(|parent| !parent.is_null()) {
                                let text = match parent {
                                    Value::String(text) => text.clone(),
                                    Value::Object(map) if map.len() == 1 => map
                                        .iter()
                                        .map(|(key, value)| match value.as_u64() {
                                            Some(number) => format!("{key}: {number}"),
                                            None => format!("{key}: {value}"),
                                        })
                                        .next()
                                        .unwrap_or_default(),
                                    _ => parent.to_string(),
                                };
                                format!("{} {text}", lang.t("drawing-view-parent", "parent"))
                            } else if let Some(source) = view.get("source").and_then(Value::as_object) {
                                let document = source.get("document").and_then(Value::as_str).unwrap_or_default();
                                let level = source.get("level").and_then(Value::as_str);
                                let output = source.get("output").and_then(Value::as_str).unwrap_or_default();
                                let text = match (document.is_empty(), level) {
                                    (false, Some(level)) => format!("{document} [{level}]"),
                                    (false, None) => document.to_string(),
                                    (true, _) => output.to_string(),
                                };
                                if text.is_empty() { String::new() } else { format!("{} {text}", lang.t("drawing-view-source", "source")) }
                            } else {
                                String::new()
                            };
                            if !detail.is_empty() {
                                label.push_str(&format!(" · {detail}"));
                            }
                            label
                        })
                        .collect()
                })
                .unwrap_or_default();
            let dimensions = metadata
                .and_then(|m| m.get(METADATA_KEY))
                .and_then(Value::as_array)
                .map(|dimensions| {
                    dimensions
                        .iter()
                        .enumerate()
                        .map(|(index, dimension)| {
                            let direction = dimension.get("direction").and_then(Value::as_str).unwrap_or("?");
                            let view = match dimension.get("view") {
                                Some(Value::String(view)) => view.clone(),
                                Some(view) => view.to_string(),
                                None => "flat".into(),
                            };
                            format!("{}: {direction} ({view})", index + 1)
                        })
                        .collect()
                })
                .unwrap_or_default();
            let orientation = match doc.sheet_orientation(index) {
                Ok(Orientation::Landscape) => "landscape",
                Ok(Orientation::Portrait) | Err(_) => "portrait",
            };
            SheetRow {
                name: sheet.get("name").and_then(Value::as_str).unwrap_or("?").to_string(),
                standard: sheet.get("standard").and_then(Value::as_str).unwrap_or_default().to_string(),
                format: sheet.get("format").and_then(Value::as_str).unwrap_or_default().to_string(),
                orientation: orientation.to_string(),
                views,
                dimensions,
            }
        })
        .collect()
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

impl Standalone {
    pub(crate) fn open(path: std::path::PathBuf, ctx: egui::Context, sources: OpenModels) -> Self {
        let project_root = datum_model::workspace::project_root(&path);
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
            render_needed: false,
            project_root,
            tree: None,
            tree_lang: String::new(),
            standards: None,
            formats: None,
            standards_popup_open: false,
            formats_popup_open: false,
            #[cfg(test)]
            tree_builds: 0,
            #[cfg(test)]
            standards_loads: 0,
            #[cfg(test)]
            formats_loads: 0,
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
                self.invalidate_document_cache();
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
                self.invalidate_document_cache();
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
                self.invalidate_document_cache();
            }
            Err(error) => self.error = Some(error.clone()),
        }
        result
    }

    fn invalidate_document_cache(&mut self) {
        self.tree = None;
        self.standards = None;
        self.formats = None;
    }

    fn reload_standards(&self) -> Vec<String> {
        datum_model::library::load("drawing", self.project_root.as_deref()).entries.iter().map(|entry| entry.name().to_string()).collect()
    }

    fn ensure_tree(&mut self, lang: &crate::i18n::I18n) {
        if self.tree.is_none() || self.tree_lang != lang.code() {
            let rows = self.doc().map(|doc| sheet_rows(doc, lang)).unwrap_or_default();
            self.tree = Some(rows);
            self.tree_lang = lang.code().to_string();
            #[cfg(test)]
            {
                self.tree_builds += 1;
            }
        }
    }

    fn ensure_standards(&mut self) {
        if self.standards.is_none() {
            self.standards = Some(self.reload_standards());
            #[cfg(test)]
            {
                self.standards_loads += 1;
            }
        }
    }

    fn ensure_formats(&mut self, index: usize) {
        if self.formats.is_none() {
            let formats = self.doc().and_then(|doc| doc.sheet_formats(index).ok()).unwrap_or_default();
            self.formats = Some(formats);
            #[cfg(test)]
            {
                self.formats_loads += 1;
            }
        }
    }

    pub(crate) fn add_sheet(&mut self, standard: &str, format: &str) -> Result<usize, String> {
        let result = self.session_edit(|session| session.add_sheet(standard, format));
        if let Ok(index) = result {
            self.selected_sheet = index;
        }
        result
    }

    pub(crate) fn remove_sheet(&mut self, index: usize) -> Result<(), String> {
        let result = self.session_edit(|session| session.remove_sheet(index));
        if result.is_ok() {
            let len = self.doc().map_or(0, |doc| doc.sheets().len());
            self.selected_sheet = self.selected_sheet.min(len.saturating_sub(1));
        }
        result
    }

    pub(crate) fn rename_sheet(&mut self, index: usize, name: &str) -> Result<(), String> {
        self.session_edit(|session| session.rename_sheet(index, name))
    }

    pub(crate) fn update_sheet_format(&mut self, index: usize, format: &str, orientation: Option<&str>) -> Result<(), String> {
        self.session_edit(|session| session.update_sheet_format(index, format, orientation))
    }

    pub(crate) fn update_sheet_standard(&mut self, index: usize, standard: &str) -> Result<(), String> {
        self.session_edit(|session| session.update_sheet_standard(index, standard))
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

    fn show_tree(&mut self, ui: &mut egui::Ui, lang: &crate::i18n::I18n) {
        if self.session.is_none() {
            return;
        }
        self.ensure_tree(lang);
        let len = self.tree.as_ref().map_or(0, Vec::len);
        if len == 0 {
            return;
        }
        self.selected_sheet = self.selected_sheet.min(len - 1);
        let selected = self.selected_sheet;
        let mut select = None;
        let mut add = false;
        let mut remove = false;
        let mut rename_buf = self.rename.take();
        {
            let Some(rows) = self.tree.as_ref() else { return };
            ui.horizontal_wrapped(|ui| {
                if ui.button(lang.t("drawing-sheet-add", "Add sheet")).clicked() {
                    add = true;
                }
                if ui.add_enabled(rows.len() > 1, egui::Button::new(lang.t("drawing-sheet-remove", "Remove sheet"))).clicked() {
                    remove = true;
                }
            });
            egui::ScrollArea::vertical().max_height(170.0).id_salt("drawing-document-tree").show(ui, |ui| {
                for (index, row) in rows.iter().enumerate() {
                    ui.horizontal(|ui| {
                        let text = format!("{} — {} {}", row.name, row.standard, row.format);
                        if ui.selectable_label(selected == index, text).clicked() {
                            select = Some(index);
                        }
                    });
                    if !row.views.is_empty() || !row.dimensions.is_empty() {
                        ui.indent(("drawing-sheet-details", index), |ui| {
                            if !row.views.is_empty() {
                                ui.label(lang.t("drawing-views", "Views"));
                                for view in &row.views {
                                    ui.weak(view);
                                }
                            }
                            if !row.dimensions.is_empty() {
                                ui.label(format!("{}: {}", lang.t("drawing-dimensions", "Dimensions"), row.dimensions.len()));
                                for dimension in &row.dimensions {
                                    ui.weak(dimension);
                                }
                            }
                        });
                    }
                }
            });
        }
        if let Some(index) = select {
            self.selected_sheet = index;
            rename_buf = None;
            self.formats = None;
        }
        let selected_now = self.selected_sheet.min(len - 1);
        let controls = ui.make_persistent_id("child");
        let standard_popup = controls.with("drawing-sheet-standard").with("popup");
        let format_popup = controls.with("drawing-sheet-format").with("popup");
        let standard_open = egui::Popup::is_id_open(ui.ctx(), standard_popup);
        if standard_open && !self.standards_popup_open {
            self.standards = None;
        }
        self.standards_popup_open = standard_open;
        let format_open = egui::Popup::is_id_open(ui.ctx(), format_popup);
        if format_open && !self.formats_popup_open {
            self.formats = None;
        }
        self.formats_popup_open = format_open;
        self.ensure_standards();
        self.ensure_formats(selected_now);
        let (add_format, current_format) = {
            let Some(rows) = self.tree.as_ref() else { return };
            let row = &rows[selected_now];
            (if row.standard == "ESKD" { row.format.clone() } else { "A4".into() }, row.format.clone())
        };
        let mut start_rename = None;
        let mut commit_rename = None;
        let mut standard_change = None;
        let mut format_change = None;
        let mut orientation_change = None;
        {
            let Some(rows) = self.tree.as_ref() else { return };
            let row = &rows[selected_now];
            let Some(standards) = self.standards.as_ref() else { return };
            let Some(formats) = self.formats.as_ref() else { return };
            ui.separator();
            ui.horizontal_wrapped(|ui| {
                if let Some((index, text)) = &mut rename_buf {
                    if *index == selected_now {
                        ui.label(lang.t("drawing-sheet-name", "Name"));
                        let response = ui.add(egui::TextEdit::singleline(text).id_salt("drawing-sheet-rename").desired_width(140.0));
                        if ui.button(lang.t("drawing-sheet-rename", "Rename")).clicked()
                            || response.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter))
                        {
                            commit_rename = Some((*index, text.clone()));
                        }
                    }
                } else if ui.button(lang.t("drawing-sheet-rename", "Rename")).clicked() {
                    start_rename = Some((selected_now, row.name.clone()));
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
                if !formats.is_empty() {
                    ui.label(lang.t("drawing-sheet-format", "Format"));
                    egui::ComboBox::from_id_salt("drawing-sheet-format").selected_text(&row.format).show_ui(ui, |ui| {
                        for name in formats {
                            if ui.selectable_label(*name == row.format, name).clicked() && *name != row.format {
                                format_change = Some(name.clone());
                                ui.close();
                            }
                        }
                    });
                }
                ui.label(lang.t("drawing-sheet-orientation", "Orientation"));
                let orientation = row.orientation.as_str();
                for (value, label) in [
                    ("portrait", lang.t("drawing-orientation-portrait", "Portrait")),
                    ("landscape", lang.t("drawing-orientation-landscape", "Landscape")),
                ] {
                    if ui.selectable_label(orientation == value, label).clicked() && orientation != value {
                        orientation_change = Some(value);
                    }
                }
            });
        }
        if let Some((index, text)) = start_rename {
            rename_buf = Some((index, text));
        }
        if let Some((index, text)) = commit_rename
            && self.rename_sheet(index, &text).is_ok()
        {
            rename_buf = None;
        }
        self.rename = rename_buf;
        if add {
            let _ = self.add_sheet("ESKD", &add_format);
        }
        if remove {
            let _ = self.remove_sheet(selected_now);
        }
        if let Some(name) = standard_change {
            let _ = self.update_sheet_standard(selected_now, &name);
        }
        if let Some(name) = format_change {
            let _ = self.update_sheet_format(selected_now, &name, None);
        }
        if let Some(orientation) = orientation_change {
            let _ = self.update_sheet_format(selected_now, &current_format, Some(orientation));
        }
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
                        self.invalidate_document_cache();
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
        let mut save_clicked = false;
        let mut undo_clicked = false;
        let mut redo_clicked = false;
        let mut reload = false;
        ui.horizontal_wrapped(|ui| {
            let name = self.path.file_name().unwrap_or_default().to_string_lossy();
            let label = if self.is_modified() { format!("• {name}") } else { name.into_owned() };
            ui.strong(label).on_hover_text(self.path.display().to_string());
            let has_session = self.session.is_some();
            if ui.add_enabled(has_session, egui::Button::new(lang.t("drawing-save", "Save"))).clicked() {
                save_clicked = true;
            }
            if ui.add_enabled(self.can_undo(), egui::Button::new(lang.t("drawing-undo", "Undo"))).clicked() {
                undo_clicked = true;
            }
            if ui.add_enabled(self.can_redo(), egui::Button::new(lang.t("drawing-redo", "Redo"))).clicked() {
                redo_clicked = true;
            }
            if ui.button(lang.t("drawing-reload", "Refresh drawing")).clicked() {
                reload = true;
            }
        });
        if save_clicked {
            let _ = self.save();
        }
        if undo_clicked {
            let _ = self.undo();
        }
        if redo_clicked {
            let _ = self.redo();
        }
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
        self.show_tree(ui, lang);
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
        for _ in 0..500 {
            drawing.poll_preview();
            if drawing.pending.is_none() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("preview did not finish");
    }

    fn run_show_with_popup(drawing: &mut Standalone, ctx: &egui::Context, popup: Option<&str>) {
        let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(900.0, 700.0))), ..Default::default() };
        let mut output = ctx.run_ui(input, |ui| {
            if let Some(salt) = popup {
                let id = ui.make_persistent_id("child").with(salt).with("popup");
                egui::Popup::open_id(ui.ctx(), id);
            } else {
                egui::Popup::close_all(ui.ctx());
            }
            drawing.show(ui, &Default::default(), &crate::i18n::I18n::of("en"), |_| None, OpenModels::default);
        });
        output.textures_delta.clear();
    }

    fn run_show(drawing: &mut Standalone, ctx: &egui::Context) {
        run_show_with_popup(drawing, ctx, None);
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
        let saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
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
    fn standalone_tree_caches_rows_and_effective_orientation() {
        use std::fs;
        let dir = std::env::temp_dir().join(format!("datum-ui-standalone-cache-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("standalone.drawing.json");
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/drawings/standalone.drawing.json");
        fs::copy(fixture, &path).unwrap();
        let ctx = egui::Context::default();
        let mut drawing = Standalone::open(path.clone(), ctx.clone(), OpenModels::default());
        wait_for_preview(&mut drawing);
        run_show(&mut drawing, &ctx);
        wait_for_preview(&mut drawing);
        assert_eq!((drawing.tree_builds, drawing.standards_loads, drawing.formats_loads), (1, 1, 1));
        let row = &drawing.tree.as_ref().unwrap()[0];
        assert_eq!((row.format.as_str(), row.orientation.as_str()), ("A4", "portrait"));
        assert!(drawing.formats.as_ref().unwrap().contains(&"A3".to_string()));
        assert!(drawing.standards.as_ref().unwrap().contains(&"ESKD".to_string()));

        run_show(&mut drawing, &ctx);
        wait_for_preview(&mut drawing);
        assert_eq!((drawing.tree_builds, drawing.standards_loads, drawing.formats_loads), (1, 1, 1), "a quiet frame uses the cache");
        assert_eq!(drawing.tree.as_ref().unwrap()[0].name, "sheet");

        run_show_with_popup(&mut drawing, &ctx, Some("drawing-sheet-standard"));
        wait_for_preview(&mut drawing);
        assert_eq!(drawing.standards_loads, 2, "opening the standard popup refreshes the list once");
        run_show_with_popup(&mut drawing, &ctx, Some("drawing-sheet-standard"));
        wait_for_preview(&mut drawing);
        assert_eq!(drawing.standards_loads, 2, "the open popup does not reload every frame");
        assert_eq!(drawing.formats_loads, 1);
        run_show_with_popup(&mut drawing, &ctx, Some("drawing-sheet-format"));
        wait_for_preview(&mut drawing);
        assert_eq!(drawing.formats_loads, 2, "opening the format popup refreshes the list once");
        run_show_with_popup(&mut drawing, &ctx, Some("drawing-sheet-format"));
        wait_for_preview(&mut drawing);
        assert_eq!(drawing.formats_loads, 2, "the open popup does not reload every frame");
        run_show(&mut drawing, &ctx);
        wait_for_preview(&mut drawing);
        assert!(!drawing.formats_popup_open);
        run_show_with_popup(&mut drawing, &ctx, Some("drawing-sheet-format"));
        wait_for_preview(&mut drawing);
        assert_eq!(drawing.formats_loads, 3, "a reopened popup refreshes again");

        drawing.update_sheet_format(0, "A3", None).unwrap();
        run_show(&mut drawing, &ctx);
        wait_for_preview(&mut drawing);
        assert_eq!(drawing.tree_builds, 2);
        assert_eq!(drawing.formats_loads, 4);
        let row = &drawing.tree.as_ref().unwrap()[0];
        assert_eq!((row.format.as_str(), row.orientation.as_str()), ("A3", "landscape"));
        assert!(drawing.formats.as_ref().unwrap().contains(&"A3".to_string()));

        drawing.update_sheet_format(0, "A3", Some("portrait")).unwrap();
        run_show(&mut drawing, &ctx);
        wait_for_preview(&mut drawing);
        assert_eq!(drawing.tree_builds, 3);
        assert_eq!(drawing.tree.as_ref().unwrap()[0].orientation, "portrait");

        drawing.add_sheet("ESKD", "A4").unwrap();
        run_show(&mut drawing, &ctx);
        wait_for_preview(&mut drawing);
        assert_eq!(drawing.tree_builds, 4);
        assert_eq!(drawing.tree.as_ref().unwrap().len(), 2);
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
        let doc = DrawingDocument::open(&path).unwrap();
        let rows = sheet_rows(&doc, &crate::i18n::I18n::of("en"));
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].views.len(), 5);
        assert_eq!(rows[1].dimensions.len(), 3);
        assert!(rows[1].views[0].contains("front") && rows[1].views[0].contains("a.json"));
        assert!(rows[0].views[1].contains("parent"));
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
