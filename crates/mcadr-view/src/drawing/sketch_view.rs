//! Choosing and placing a linked model sketch on a standalone drawing (D481).

use std::path::{Path, PathBuf};

use mcadr_model::drawing::{SketchChoice, SketchView, ViewSource};

use crate::app::OpenModels;
use crate::i18n::I18n;

#[derive(Default)]
pub(super) struct SketchViewTool {
    active: bool,
    model: Option<PathBuf>,
    level: Option<String>,
    levels: Vec<String>,
    sketches: Vec<SketchChoice>,
    selected: usize,
    template: Option<SketchView>,
    error: Option<String>,
}

impl SketchViewTool {
    pub(super) fn is_active(&self) -> bool {
        self.active
    }

    pub(super) fn cancel(&mut self) {
        self.active = false;
        self.template = None;
    }

    fn load(&mut self, drawing: &Path, model: &Path, sources: &OpenModels) -> Result<(), String> {
        let disk;
        let doc = match sources.lookup(model) {
            Some(doc) => doc,
            None => {
                disk = mcadr_model::parse_doc(&std::fs::read_to_string(model).map_err(|error| format!("{}: {error}", model.display()))?)
                    .map_err(|error| error.to_string())?;
                &disk
            }
        };
        self.levels = doc.levels.keys().cloned().collect();
        self.level = self.level.take().filter(|name| doc.levels.contains_key(name));
        self.sketches = ViewSource::sketch_choices(drawing, model, doc, self.level.as_deref())?;
        Ok(())
    }

    fn reload(&mut self, drawing: &Path, sources: &OpenModels) {
        self.template = None;
        self.error = None;
        let Some(model) = self.model.clone() else {
            self.levels.clear();
            self.sketches.clear();
            self.selected = 0;
            return;
        };
        match self.load(drawing, &model, sources) {
            Ok(()) => {
                if self.selected >= self.sketches.len() {
                    self.selected = 0;
                }
                self.update_template(drawing);
            }
            Err(error) => {
                self.levels.clear();
                self.sketches.clear();
                self.selected = 0;
                self.error = Some(error);
            }
        }
    }

    fn update_template(&mut self, drawing: &Path) {
        self.template = None;
        let Some(model) = self.model.as_deref() else { return };
        let Some(choice) = self.sketches.get(self.selected) else { return };
        match SketchView::new(drawing, model, self.level.clone(), choice.reference, [0.0, 0.0], 1.0) {
            Ok(template) => self.template = Some(template),
            Err(error) => self.error = Some(error),
        }
    }

    pub(super) fn panel(
        &mut self,
        ui: &mut egui::Ui,
        lang: &I18n,
        drawing: &Path,
        pick: impl FnOnce(Option<PathBuf>) -> Option<PathBuf>,
        mut sources: impl FnMut() -> OpenModels,
    ) -> Option<SketchView> {
        if !self.active {
            if ui
                .button(lang.t("drawing-sketch-view", "Model sketch"))
                .on_hover_text(lang.t("drawing-sketch-view-hint", "Place a sketch of a model without building its body"))
                .clicked()
            {
                self.active = true;
                self.error = None;
                let captured = sources();
                if self.model.is_none()
                    && let Some(model) = captured.default_model()
                {
                    self.model = Some(model.path.clone());
                    self.level = model.level.clone();
                }
                self.reload(drawing, &captured);
            }
            return None;
        }
        if ui.input(|input| input.key_pressed(egui::Key::Escape)) {
            self.cancel();
            return None;
        }
        let captured = sources();
        let open: Vec<(PathBuf, Option<String>)> = captured.open_models().iter().map(|model| (model.path.clone(), model.level.clone())).collect();
        let mut chosen_model = None;
        let mut chosen_level: Option<Option<String>> = None;
        let mut selected_sketch = None;
        let mut cancel = false;
        egui::CollapsingHeader::new(lang.t("drawing-sketch-view", "Model sketch")).default_open(true).show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                if ui.button(lang.t("drawing-sketch-stop", "Stop sketch view")).clicked() {
                    cancel = true;
                }
                if !open.is_empty() {
                    let current = self.model.as_ref().and_then(|path| path.file_name()).unwrap_or_default().to_string_lossy();
                    egui::ComboBox::from_id_salt("linked-sketch-model").selected_text(current).show_ui(ui, |ui| {
                        for (path, level) in &open {
                            let selected = self.model.as_deref() == Some(path.as_path());
                            if ui.selectable_label(selected, path.file_name().unwrap_or_default().to_string_lossy()).clicked() {
                                chosen_model = Some((path.clone(), level.clone()));
                            }
                        }
                    });
                }
                if ui.button(lang.t("drawing-sketch-choose-model", "Choose model file…")).clicked()
                    && let Some(path) = pick(drawing.parent().map(Path::to_owned))
                {
                    chosen_model = Some((path, None));
                }
                if let Some(model) = &self.model {
                    ui.label(model.file_name().unwrap_or_default().to_string_lossy()).on_hover_text(model.display().to_string());
                }
                if !self.levels.is_empty() {
                    let base = lang.t("drawing-source-base", "Base model");
                    let current = self.level.as_deref().unwrap_or(base).to_owned();
                    egui::ComboBox::from_id_salt("linked-sketch-level").selected_text(current).show_ui(ui, |ui| {
                        for name in std::iter::once(None).chain(self.levels.iter().map(Some)) {
                            let label = name.map_or(base, String::as_str);
                            if ui.selectable_label(self.level.as_ref() == name, label).clicked() {
                                chosen_level = Some(name.cloned());
                            }
                        }
                    });
                }
                if !self.sketches.is_empty() {
                    let current = self.sketches.get(self.selected).map_or("—", |choice| choice.name.as_str());
                    egui::ComboBox::from_id_salt("linked-sketch").selected_text(current).show_ui(ui, |ui| {
                        for (index, choice) in self.sketches.iter().enumerate() {
                            if ui.selectable_label(self.selected == index, choice.name.as_str()).clicked() {
                                selected_sketch = Some(index);
                            }
                        }
                    });
                }
            });
            if let Some(error) = &self.error {
                ui.colored_label(ui.visuals().error_fg_color, error);
            } else if self.model.is_some() && self.sketches.is_empty() {
                ui.label(lang.t("drawing-sketch-none", "No sketches in this configuration."));
            }
            if self.template.is_some() {
                ui.label(lang.t("drawing-sketch-place", "Click the sheet to place the sketch · Esc to cancel"));
            }
        });
        if cancel {
            self.cancel();
            return None;
        }
        if let Some((model, level)) = chosen_model {
            self.model = Some(model);
            self.level = level;
            self.selected = 0;
            self.reload(drawing, &captured);
        } else if let Some(level) = chosen_level {
            self.level = level;
            self.reload(drawing, &captured);
        } else if let Some(index) = selected_sketch {
            self.selected = index;
            self.update_template(drawing);
        }
        self.template.clone()
    }
}
