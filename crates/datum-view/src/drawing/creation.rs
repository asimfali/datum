//! Placement on independent drawings. Each preview belongs to one evaluated output.
use super::*;
use crate::i18n::I18n;
use datum_model::drawing::{DrawingView as View, ProjectionPreview, ViewSource};
use std::sync::mpsc::{Receiver, TryRecvError};

struct Outputs {
    path: PathBuf,
    levels: Vec<String>,
    level: Option<String>,
    choices: Vec<(String, ViewSource, datum_graph::ValueRef)>,
    selected: usize,
}

#[derive(Default)]
struct Source {
    outputs: Option<Outputs>,
    pending: Option<Receiver<Result<Outputs, String>>>,
    initial: Option<PathBuf>,
    isolation: Option<Box<crate::app::Isolation>>,
}

impl Source {
    fn load(&mut self, ctx: egui::Context, drawing: PathBuf, path: PathBuf, level: Option<String>, models: OpenModels) {
        let (tx, rx) = std::sync::mpsc::channel();
        self.pending = Some(rx);
        self.outputs = None;
        std::thread::spawn(move || {
            let result = (|| {
                let disk;
                let doc = if let Some(doc) = models.lookup(&path) {
                    doc
                } else {
                    disk = datum_model::parse_doc(&std::fs::read_to_string(&path).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
                    &disk
                };
                let levels = doc.levels.keys().cloned().collect();
                let choices = ViewSource::choices(&drawing, &path, doc, level.as_deref())?;
                Ok(Outputs { path, levels, level, choices, selected: 0 })
            })();
            let _ = tx.send(result);
            ctx.request_repaint();
        });
    }

    fn controls(
        &mut self,
        ui: &mut egui::Ui,
        lang: &I18n,
        pick: impl FnOnce(Option<PathBuf>) -> Option<PathBuf>,
        drawing: &Path,
        models: &mut impl FnMut() -> OpenModels,
    ) -> Result<(), String> {
        if let Some(rx) = &self.pending {
            match rx.try_recv() {
                Ok(result) => {
                    self.pending = None;
                    self.outputs = Some(result?);
                }
                Err(TryRecvError::Empty) => {
                    ui.spinner();
                }
                Err(e) => {
                    self.pending = None;
                    return Err(e.to_string());
                }
            }
        }
        let mut load = self.initial.take().map(|path| (path, None));
        if ui.button(lang.t("drawing-source-file", "Choose model…")).clicked()
            && let Some(path) = pick(drawing.parent().map(Path::to_owned))
        {
            load = Some((path, None));
        }
        if let Some(out) = &mut self.outputs {
            ui.label(out.path.file_name().unwrap_or_default().to_string_lossy()).on_hover_text(out.path.display().to_string());
            if !out.levels.is_empty() {
                let root = lang.t("drawing-source-base", "Base model");
                egui::ComboBox::from_id_salt("level").selected_text(out.level.as_deref().unwrap_or(root)).show_ui(ui, |ui| {
                    for name in std::iter::once(None).chain(out.levels.iter().map(Some)) {
                        if ui.selectable_label(out.level.as_ref() == name, name.map_or(root, String::as_str)).clicked() {
                            load = Some((out.path.clone(), name.cloned()));
                            ui.close();
                        }
                    }
                });
            }
            if let Some((name, _, _)) = out.choices.get(out.selected) {
                egui::ComboBox::from_id_salt("body").selected_text(name).show_ui(ui, |ui| {
                    for (i, (name, _, _)) in out.choices.iter().enumerate() {
                        ui.selectable_value(&mut out.selected, i, name);
                    }
                });
                if ui.button(lang.t("drawing-direction-3d", "Direction from 3D")).clicked() {
                    let (name, source, value) = &out.choices[out.selected];
                    self.isolation = Some(Box::new(crate::app::Isolation::from_output(value, name, source.level.as_deref(), Default::default())));
                    ui.ctx().request_repaint();
                }
            } else {
                ui.label(lang.t("drawing-no-body", "No bodies in this configuration."));
            }
        }
        if let Some((path, level)) = load {
            self.load(ui.ctx().clone(), drawing.to_owned(), path, level, models());
        }
        Ok(())
    }
}

struct Draft {
    sheet: String,
    view: View,
    output: datum_graph::ValueRef,
    projection: Arc<ProjectionPreview>,
    source: Option<ViewSource>,
}

pub(super) struct Command {
    source: Option<Source>,
    direction: Option<ProjectionDirection>,
    draft: Option<Draft>,
    error: Option<String>,
}

impl Command {
    fn new(derived: bool, initial: Option<PathBuf>) -> Self {
        Self {
            source: (!derived).then_some(Source { initial, ..Default::default() }),
            direction: (!derived).then_some(ProjectionDirection::Front),
            draft: None,
            error: None,
        }
    }

    pub(super) fn placing(&self) -> bool {
        self.source.is_some() || self.draft.is_some()
    }

    fn prepare(&mut self, page: &DrawingPage, parent: Option<View>, id: u32, scale: Option<f64>) -> Result<(), String> {
        let Some(direction) = self.direction else {
            self.draft = None;
            return Ok(());
        };
        let (output, source, parent) = if let Some(source) = &self.source {
            let Some((_, source, value)) = source.outputs.as_ref().and_then(|out| out.choices.get(out.selected)) else {
                self.draft = None;
                return Ok(());
            };
            (value, Some(source), None)
        } else {
            let Some(parent) = parent.filter(|p| p.direction.shared_axis(direction).is_some()) else {
                self.draft = None;
                return Ok(());
            };
            let target = page.targets.get(&parent.key()).ok_or("missing parent output")?;
            (&target.value, None, Some(parent))
        };
        let scale_for = |projection: &ProjectionPreview| parent.map(|p| p.scale).or(scale).unwrap_or_else(|| projection.initial_scale(page));
        if let Some(draft) = &mut self.draft
            && draft.sheet == page.name
            && Arc::ptr_eq(output, &draft.output)
            && draft.view.direction == direction
            && draft.view.parent == parent.map(View::key)
            && draft.source.as_ref() == source
        {
            draft.view.scale = scale_for(&draft.projection);
            return Ok(());
        }
        let projection = page.project_body(output.body().ok_or("missing body")?, direction)?;
        let scale = scale_for(&projection);
        let view =
            View { id: Some(id), direction, scale, parent: parent.map(View::key), origin: [0.; 2], support: None, plane: None, detached: false };
        self.draft = Some(Draft { sheet: page.name.clone(), view, projection, output: Arc::clone(output), source: source.cloned() });
        Ok(())
    }

    pub(super) fn show(&self, page: &DrawingPage, painter: &egui::Painter, point: impl Fn([f64; 2]) -> Pos2, at: [f64; 2]) -> Option<View> {
        let draft = self.draft.as_ref().filter(|d| d.sheet == page.name)?;
        let mut view = draft.view;
        draft.projection.center_on(&mut view, at);
        if let Some(parent) = view.parent {
            let parent = page.views.iter().find(|v| v.key() == parent)?;
            let axis = parent.direction.shared_axis(view.direction)?;
            view.origin[axis] = parent.origin[axis];
        }
        let valid = draft.projection.fits(page, view);
        let stroke = placement::preview_stroke(valid);
        for line in draft.projection.view_lines(view) {
            painter.line_segment(line.map(&point), stroke);
        }
        valid.then_some(view)
    }
}

fn title(lang: &I18n, derived: bool) -> &str {
    if derived { lang.t("drawing-view-projected", "Projected view") } else { lang.t("drawing-view-create", "Create view") }
}

impl Standalone {
    pub(crate) fn picking_direction(&self) -> bool {
        self.view.creation.as_ref().and_then(|cmd| cmd.source.as_ref()).is_some_and(|source| source.isolation.is_some())
    }

    pub(crate) fn visible_output(&mut self) -> Option<&mut crate::app::Isolation> {
        self.view.creation.as_mut().and_then(|cmd| cmd.source.as_mut()).and_then(|source| source.isolation.as_deref_mut()).or(self.isolation.as_mut())
    }

    pub(crate) fn cube_direction(&mut self, d: [i8; 3]) -> bool {
        if let Some(cmd) = &mut self.view.creation
            && let Some(source) = &mut cmd.source
        {
            source.isolation = None;
            cmd.direction = Some(ProjectionDirection::from_cube(d));
            cmd.draft = None;
            return true;
        }
        false
    }

    pub(super) fn view_toolbar(&mut self, ui: &mut egui::Ui, lang: &I18n) {
        ui.separator();
        ui.label(lang.t("drawing-views", "Views"));
        for derived in [false, true] {
            let active = self.view.creation.as_ref().is_some_and(|cmd| cmd.source.is_none() == derived);
            let enabled = self.preview_ready() && self.doc().is_some() && (!derived || self.pages().iter().any(|p| !p.targets.is_empty()));
            let name = title(lang, derived);
            if crate::icons::tile(ui, name, name, active, enabled, |p, c, color| {
                let stroke = Stroke::new(1.4, color);
                let rect = |x, y, w, h| Rect::from_center_size(c + egui::vec2(x, y), egui::vec2(w, h));
                let outline = |r| p.rect_stroke(r, 0., stroke, egui::StrokeKind::Middle);
                if derived {
                    outline(rect(-4., -3., 6., 6.));
                    outline(rect(-4., 5., 6., 3.));
                    outline(rect(4., -3., 3., 6.));
                } else {
                    outline(rect(-1., -1., 11., 9.));
                    p.line_segment([c + egui::vec2(1., 4.), c + egui::vec2(8., 4.)], stroke);
                    p.line_segment([c + egui::vec2(4.5, 0.5), c + egui::vec2(4.5, 7.5)], stroke);
                }
            })
            .clicked()
            {
                self.cancel_command();
                if !active {
                    if !derived {
                        self.clear_selection();
                    }
                    let path = self.doc().and_then(|d| d.source()).map(|p| self.path.with_file_name(p));
                    self.view.creation = Some(Command::new(derived, path));
                }
            }
        }
    }

    pub(super) fn creation_panel(
        &mut self,
        ui: &mut egui::Ui,
        lang: &I18n,
        pick: impl FnOnce(Option<PathBuf>) -> Option<PathBuf>,
        models: &mut impl FnMut() -> OpenModels,
    ) {
        let Some(mut cmd) = self.view.creation.take() else { return };
        let derived = cmd.source.is_none();
        let parent = self.selected_view().map(|(_, v)| v);
        let index = self.selected_sheet();
        let Some(sheet) = self.doc().and_then(|d| d.sheets().get(index)) else { return };
        let Some(page) = self.pages().iter().find(|p| sheet["name"] == p.name) else { return };
        let mut result = Ok(());
        egui::CollapsingHeader::new(title(lang, derived)).default_open(true).show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                if let Some(source) = &mut cmd.source {
                    result = source.controls(ui, lang, pick, &self.path, models);
                } else if let Some(parent) = parent {
                    ui.strong(dimensions::view_label(lang, parent.key()));
                    if ProjectionDirection::STANDARD.iter().all(|&d| parent.direction.shared_axis(d).is_none()) {
                        ui.label(lang.t("drawing-parent-incompatible", "Choose a standard parent view."));
                        cmd.direction = None;
                        return;
                    }
                    if cmd.direction.is_some_and(|d| parent.direction.shared_axis(d).is_none()) {
                        cmd.direction = None;
                    }
                } else {
                    ui.label(lang.t("drawing-view-select", "Select a view on the sheet"));
                    return;
                }
                for dir in ProjectionDirection::STANDARD {
                    if derived && parent.is_none_or(|p| p.direction.shared_axis(dir).is_none()) {
                        continue;
                    }
                    ui.selectable_value(&mut cmd.direction, Some(dir), super::direction_label(lang, dir));
                }
                if cmd.direction.is_some() && cmd.source.as_ref().is_none_or(|s| s.outputs.as_ref().is_some_and(|o| !o.choices.is_empty())) {
                    ui.label(lang.t("drawing-view-place", "Click to place · Esc to cancel"));
                }
            });
        });
        let ids = sheet.get("metadata").and_then(|m| m.get(VIEWS_KEY)).and_then(Value::as_array).into_iter().flatten().filter_map(|v| {
            match metadata_view_key(v) {
                Some(DimensionView::Instance(id)) => Some(id),
                _ => None,
            }
        });
        let result = result.and_then(|_| {
            let id = placement::next_instance(ids).ok_or("view IDs exhausted")?;
            cmd.prepare(page, parent, id, self.view.scale)
        });
        if let Err(error) = result {
            cmd.draft = None;
            cmd.error = Some(error);
        } else if cmd.draft.is_some() {
            cmd.error = None;
        }
        if let Some(error) = &cmd.error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
        self.view.creation = Some(cmd);
    }

    pub(super) fn commit_view(&mut self, view: View) -> Result<(), String> {
        let cmd = self.view.creation.take().ok_or("missing command")?;
        let draft = cmd.draft.ok_or("missing preview")?;
        let index = self.doc().and_then(|doc| doc.sheets().iter().position(|s| s["name"] == draft.sheet)).ok_or("missing sheet")?;
        let page = self.pages().iter().position(|p| p.name == draft.sheet).ok_or("missing sheet")?;
        self.session_edit(|session| session.add_view(index, view, draft.source.as_ref()))?;
        self.view.selected_view = Some((page, view.key()));
        self.view.selected_edge = None;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui_kittest::kittest::Queryable;

    fn place(drawing: &mut Standalone, ctx: &egui::Context, at: [f64; 2]) -> View {
        let cmd = drawing.view.creation.as_ref().unwrap();
        let page = &drawing.pages()[drawing.selected_sheet()];
        let mut placed = None;
        let mut output = ctx.run_ui(Default::default(), |ui| {
            let screen = |[x, y]: [f64; 2]| egui::pos2(x as f32, y as f32);
            assert!(cmd.show(page, ui.painter(), screen, [1., 1.]).is_none());
            placed = cmd.show(page, ui.painter(), screen, at);
        });
        output.textures_delta.clear();
        let view = placed.unwrap();
        drawing.commit_view(view).unwrap();
        drawing.start_render(ctx.clone(), OpenModels::default());
        drawing.wait_preview();
        assert!(drawing.error_text().is_none(), "{:?}", drawing.error_text());
        view
    }

    #[test]
    fn standalone_views_empty_sheet_click_and_cancel_3d() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/drawings");
        let mut drawing = Standalone::open(root.join("standalone.drawing.json"), egui::Context::default(), OpenModels::default());
        drawing.wait_preview();
        let lang = I18n::of("en");
        let mut h = egui_kittest::Harness::builder().with_size([1200., 800.]).build_ui_state(
            |ui, d: &mut Standalone| {
                ui.horizontal(|ui| d.toolbar(ui, &lang));
                if !d.picking_direction() {
                    d.show(ui, &BTreeMap::new(), &lang, |_| Some(root.join("variants/b.json")), OpenModels::default);
                }
            },
            drawing,
        );
        h.run();
        for cancel in [true, false] {
            h.get_by_label("Create view").click();
            h.run();
            h.get_by_label("Choose model…").click();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while h.query_by_label("Direction from 3D").is_none() {
                assert!(std::time::Instant::now() < deadline, "source did not load");
                h.step();
                std::thread::yield_now();
            }
            h.run();
            if cancel {
                h.get_by_label("Direction from 3D").click();
                h.run();
                assert!(h.state().picking_direction());
                h.key_press(egui::Key::Escape);
                h.run();
                assert!(!h.state().picking_direction());
                assert!(!h.state().can_undo());
            }
        }
        let pos = egui::pos2(600., 360.);
        h.hover_at(pos);
        h.run();
        for pressed in [true, false] {
            h.event(egui::Event::PointerButton { pos, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE });
            h.step();
        }
        h.run();
        let mut drawing = h.into_state();
        drawing.wait_preview();
        assert!(drawing.can_undo(), "{:?}", drawing.error_text());
        assert_eq!(drawing.pages()[0].views.len(), 1);
        assert_eq!(drawing.selection(), Some((0, DimensionView::Instance(1))));
        assert_eq!(drawing.doc().unwrap().view_source(0, DimensionView::Instance(1)).unwrap().unwrap().document, Path::new("variants/b.json"));
    }

    #[test]
    fn standalone_views_from_model_place_undo_save_and_reopen() {
        let dir = std::env::temp_dir().join(format!("datum-place-view-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let model = dir.join("part.json");
        let original = include_str!("../../../../tests/drawings/variants/b.json");
        std::fs::write(&model, original).unwrap();
        let path = dir.join("sheet.drawing.json");
        DrawingSession::new_from_model(&path, &model).unwrap().save().unwrap();
        let ctx = egui::Context::default();
        let mut drawing = Standalone::open(path.clone(), ctx.clone(), OpenModels::default());
        drawing.wait_preview();
        let lang = I18n::of("en");
        let mut h = egui_kittest::Harness::builder().with_size([1450., 500.]).build_ui_state(
            |ui, d: &mut Standalone| {
                ui.horizontal(|ui| d.toolbar(ui, &lang));
                d.creation_panel(ui, &lang, |_| None, &mut OpenModels::default);
            },
            drawing,
        );
        h.run();
        h.get_by_label("Create view").click();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while h.query_by_label("Direction from 3D").is_none() {
            assert!(std::time::Instant::now() < deadline, "source did not load");
            h.step();
            std::thread::yield_now();
        }
        h.run();
        assert!(!h.state().can_undo());
        h.get_by_label("Direction from 3D").click();
        h.run();
        assert!(h.state().picking_direction());
        assert!(h.state_mut().cube_direction([1, 1, 1]));
        assert!(!h.state().picking_direction());
        h.run();
        assert!(matches!(h.state().view.creation.as_ref().unwrap().draft.as_ref().unwrap().view.direction, ProjectionDirection::Inclined { .. }));
        h.get_by_label("FRONT").click();
        h.run();
        let front = place(h.state_mut(), &ctx, [100., 200.]);
        assert_eq!(front.direction, ProjectionDirection::Front);
        h.run();
        h.get_by_label("Projected view").click();
        h.run();
        h.get_by_label("TOP").click();
        h.run();
        let top = place(h.state_mut(), &ctx, [140., 110.]);
        assert_eq!(top.parent, Some(front.key()));
        assert_eq!(front.origin[0], top.origin[0]);
        let mut drawing = h.into_state();
        drawing.undo().unwrap();
        assert_eq!(drawing.doc().unwrap().sheets()[0]["metadata"][VIEWS_KEY].as_array().unwrap().len(), 1);
        drawing.undo().unwrap();
        assert!(!drawing.is_modified());
        assert_eq!(drawing.doc().unwrap().source(), Some(Path::new("part.json")));
        drawing.redo().unwrap();
        drawing.redo().unwrap();
        drawing.save().unwrap();
        let doc = DrawingDocument::open(&path).unwrap();
        let preview = DrawingPreview::default().render(&doc).unwrap();
        assert_eq!(preview.pages[0].views, [front, top]);
        assert_eq!(doc.view_source(0, top.key()).unwrap().unwrap().document, Path::new("part.json"));
        assert_eq!(std::fs::read_to_string(model).unwrap(), original);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn standalone_views_projection_uses_exact_parent_on_mixed_sheet() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/drawings/variants/example.drawing.json");
        let ctx = egui::Context::default();
        let mut drawing = Standalone::open(path, ctx.clone(), OpenModels::default());
        drawing.wait_preview();
        let parent = DimensionView::Instance(2);
        drawing.select_view(1, parent);
        let mut cmd = Command::new(true, None);
        cmd.direction = Some(ProjectionDirection::Left);
        let (page, view) = drawing.selected_view().unwrap();
        cmd.prepare(page, Some(view), 6, None).unwrap();
        assert!(Arc::ptr_eq(&cmd.draft.as_ref().unwrap().output, &page.targets[&parent].value));
        drawing.view.creation = Some(cmd);
        let placed = place(&mut drawing, &ctx, [90., 150.]);
        let doc = drawing.doc().unwrap();
        assert_eq!(doc.view_source(1, placed.key()).unwrap().unwrap().level.as_deref(), Some("02"));
        assert_eq!(placed.origin[1], view.origin[1]);
        assert_eq!(drawing.pages()[1].targets[&placed.key()].level.as_deref(), Some("02"));
    }
}
