//! Floating lesson editor window in `datum-view` (D173, D230, D333).
//! Allows creating, opening, editing, recording, testing, saving, and deleting `datum-lesson/1`
//! lessons inside nested `lessons/` chapters without hand-editing JSON.

use std::path::{Path, PathBuf};

use crate::actions::ACTIONS;
use crate::i18n::I18n;
use crate::lessons::{self, Done, Lesson, Move, RecordedStep, Step};

/// Actions emitted by [`LessonEditor::show`] for [`crate::app::Viewer`] to execute.
pub enum EditorAction {
    Save { group: Option<String>, name: String, lesson: Lesson },
    Delete(PathBuf),
    CaptureStartModel { group: Option<String>, name: String },
    StartRecord,
    StopRecord,
    RollbackRecord,
    StartPickPlace,
    CancelPickPlace,
    RunToStep { lesson: Lesson, base_dir: Option<PathBuf>, target: usize },
    TestStep(Step),
    RunFromStart { lesson: Lesson, base_dir: Option<PathBuf> },
}

/// State of the floating lesson editor window.
pub struct LessonEditor {
    pub open: bool,
    pub title: String,
    pub about: String,
    pub group: String,
    pub file_name: String,
    /// Optional relative path to a starter model file (e.g. `.models/flange.json`).
    pub model: Option<String>,
    /// Directory relative to which `model` is resolved (lesson's folder on disk).
    pub model_base: Option<PathBuf>,
    pub loaded_path: Option<PathBuf>,
    pub steps: Vec<Step>,
    pub selected: usize,
    at_text: String,
    show_text: String,
    done_text: String,
    show_error: Option<String>,
    done_error: Option<String>,
    confirm_overwrite: Option<PathBuf>,
    confirm_delete: bool,
    status: Option<(bool, String)>,
    /// Last rendered window rect so clicks inside the editor are ignored during recording or picking.
    pub rect: Option<egui::Rect>,
    /// Whether any text input inside the editor currently has keyboard focus.
    pub has_focus: bool,
}

impl Default for LessonEditor {
    fn default() -> Self {
        let mut ed = Self {
            open: false,
            title: String::new(),
            about: String::new(),
            group: String::new(),
            file_name: String::new(),
            model: None,
            model_base: None,
            loaded_path: None,
            steps: vec![Step::default()],
            selected: 0,
            at_text: String::new(),
            show_text: "[]".into(),
            done_text: String::new(),
            show_error: None,
            done_error: None,
            confirm_overwrite: None,
            confirm_delete: false,
            status: None,
            rect: None,
            has_focus: false,
        };
        ed.sync_step_buffers();
        ed
    }
}

impl LessonEditor {
    /// Resets the editor to a fresh empty lesson.
    pub fn reset_new(&mut self) {
        self.title.clear();
        self.about.clear();
        self.group.clear();
        self.file_name.clear();
        self.model = None;
        self.model_base = None;
        self.loaded_path = None;
        self.steps = vec![Step::default()];
        self.selected = 0;
        self.confirm_overwrite = None;
        self.confirm_delete = false;
        self.status = None;
        self.sync_step_buffers();
    }

    /// Loads an existing lesson entry from `lessons/` into the editor.
    pub fn load(&mut self, item: &lessons::Read) {
        let Ok(lesson) = &item.lesson else { return };
        self.title = lesson.title.clone();
        self.about = lesson.about.clone();
        self.group = item.group.clone().unwrap_or_default();
        self.file_name = item.path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        self.model = lesson.model.clone();
        self.model_base = item.path.parent().map(Path::to_path_buf);
        self.loaded_path = Some(item.path.clone());
        self.steps = if lesson.steps.is_empty() { vec![Step::default()] } else { lesson.steps.clone() };
        self.selected = 0;
        self.confirm_overwrite = None;
        self.confirm_delete = false;
        self.status = None;
        self.sync_step_buffers();
    }

    /// Applies the result of a finished step recording to the currently selected step.
    pub fn apply_recorded(&mut self, recorded: RecordedStep) {
        if let Some(step) = self.steps.get_mut(self.selected) {
            step.show = recorded.show;
            step.at = recorded.at;
            step.done = recorded.done;
        }
        self.sync_step_buffers();
    }

    /// Adds a picked UI spot (and its always-shown parent menu fallback if any) to the selected step's highlight list.
    pub fn add_highlight(&mut self, name: &str) {
        if let Some(step) = self.steps.get_mut(self.selected) {
            if !step.at.iter().any(|s| s == name) {
                step.at.insert(0, name.to_string());
            }
            if let Some(parent) = lessons::parent_menu(name)
                && !step.at.iter().any(|s| s == parent)
            {
                step.at.push(parent.to_string());
            }
        }
        self.sync_step_buffers();
    }

    /// Records the outcome of saving, deleting, or testing a step.
    pub fn set_status(&mut self, is_error: bool, message: impl Into<String>) {
        self.status = Some((is_error, message.into()));
    }

    /// Marks the lesson as saved at `path`.
    pub fn mark_saved(&mut self, path: PathBuf, message: String) {
        self.model_base = path.parent().map(Path::to_path_buf);
        self.loaded_path = Some(path);
        self.confirm_overwrite = None;
        self.set_status(false, message);
    }

    /// Sets the captured starter model relative path and its base directory.
    pub fn set_start_model(&mut self, rel: String, base_dir: PathBuf, message: String) {
        self.model = Some(rel);
        self.model_base = Some(base_dir);
        self.set_status(false, message);
    }

    /// Builds a [`Lesson`] from the current editor fields.
    pub fn build_lesson(&self) -> Lesson {
        let mut lesson = Lesson::new(self.title.trim(), self.about.trim(), self.steps.clone());
        lesson.model = self.model.clone();
        lesson
    }

    /// Returns the first validation error (from JSON buffers or [`Lesson::check`]), if any.
    pub fn validation_error(&self) -> Option<String> {
        if let Some(e) = &self.show_error {
            return Some(format!("show: {e}"));
        }
        if let Some(e) = &self.done_error {
            return Some(format!("done: {e}"));
        }
        if self.title.trim().is_empty() {
            return Some("title is empty".into());
        }
        if let Some(k) = self.steps.iter().position(|s| s.what.trim().is_empty()) {
            return Some(format!("step {}: `what` is empty", k + 1));
        }
        self.build_lesson().check().err()
    }

    fn validation_error_text(&self, i18n: &I18n) -> Option<String> {
        if let Some(e) = &self.show_error {
            return Some(format!("show: {e}"));
        }
        if let Some(e) = &self.done_error {
            return Some(format!("done: {e}"));
        }
        if self.title.trim().is_empty() {
            return Some(i18n.t("lesson-editor-err-title", "Enter lesson title").to_string());
        }
        if let Some(k) = self.steps.iter().position(|s| s.what.trim().is_empty()) {
            let n = (k + 1).to_string();
            return Some(i18n.f("lesson-editor-err-what", "Step { $n }: fill \"What to do\"", &[("n", &n)]));
        }
        self.build_lesson().check().err()
    }

    /// Whether the lesson has no starter model and starts using model/sketch actions before any
    /// step creates or opens a model.
    fn needs_start_model_hint(&self) -> bool {
        if self.model.is_some() {
            return false;
        }
        for step in &self.steps {
            let opens_model = step.done.window.as_ref().and_then(|w| w.get("model")).is_some_and(|v| v == &serde_json::Value::Bool(true))
                || step.show.iter().any(|m| matches!(m, Move::Key(k) | Move::Click(k) if matches!(k.as_str(), "file.new" | "file.open")));
            if opens_model {
                return false;
            }
            let uses_model = step.show.iter().any(|m| match m {
                Move::Sketch(_) | Move::SketchMm(_) | Move::Curve(_) => true,
                Move::Key(k) | Move::Click(k) | Move::Point(k) => {
                    k.starts_with("sketch.") || k.starts_with("part.") || k.starts_with("sheet.") || k.starts_with("model.")
                }
                _ => false,
            });
            if uses_model {
                return true;
            }
        }
        false
    }

    fn sync_step_buffers(&mut self) {
        if self.steps.is_empty() {
            self.steps.push(Step::default());
        }
        self.selected = self.selected.min(self.steps.len() - 1);
        let step = &self.steps[self.selected];
        self.at_text = step.at.join(", ");
        self.show_text = serde_json::to_string_pretty(&step.show).unwrap_or_else(|_| "[]".into());
        self.done_text = if step.done.is_empty() { String::new() } else { serde_json::to_string_pretty(&step.done).unwrap_or_default() };
        self.show_error = None;
        self.done_error = None;
    }

    fn select_step(&mut self, idx: usize) {
        self.selected = idx.min(self.steps.len().saturating_sub(1));
        self.sync_step_buffers();
    }

    /// Renders the floating lesson editor window and returns any requested actions.
    #[allow(clippy::too_many_arguments)]
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        i18n: &I18n,
        all_lessons: &[lessons::Read],
        recording_moves: Option<usize>,
        picking_place: bool,
        testing: bool,
        has_model: bool,
        folder: Option<&Path>,
    ) -> Vec<EditorAction> {
        if !self.open {
            self.rect = None;
            self.has_focus = false;
            return Vec::new();
        }
        let mut actions = Vec::new();
        let mut open = self.open;
        let mut editor_focus = false;
        let is_recording = recording_moves.is_some();
        let busy = is_recording || testing || picking_place;

        let resp = egui::Window::new(i18n.t("lesson-editor-title", "Lesson Editor"))
            .id(egui::Id::new("datum_lesson_editor"))
            .open(&mut open)
            .collapsible(true)
            .resizable(true)
            .default_pos([16.0, 64.0])
            .default_width(440.0)
            .show(ctx, |ui| {
                // Top toolbar: New, Open, Save, Delete, Run.
                ui.horizontal_wrapped(|ui| {
                    if ui.add_enabled(!busy, egui::Button::new(i18n.t("lesson-editor-new", "New"))).clicked() {
                        self.reset_new();
                    }
                    ui.add_enabled_ui(!busy, |ui| {
                        ui.menu_button(i18n.t("lesson-editor-open", "Open"), |ui| {
                            if all_lessons.is_empty() {
                                ui.weak(i18n.t("lesson-editor-no-lessons", "No lessons"));
                            } else if let Some(idx) = open_tree(ui, all_lessons, None) {
                                self.load(&all_lessons[idx]);
                                ui.close();
                            }
                        });
                    });
                    let valid = self.validation_error().is_none();
                    if ui.add_enabled(!busy && valid, egui::Button::new(i18n.t("lesson-editor-save", "Save"))).clicked() {
                        self.request_save(folder, &mut actions);
                    }
                    if ui.add_enabled(!busy && self.loaded_path.is_some(), egui::Button::new(i18n.t("lesson-editor-delete", "Delete"))).clicked() {
                        self.confirm_delete = true;
                        self.confirm_overwrite = None;
                    }
                    if ui.add_enabled(!busy && valid, egui::Button::new(i18n.t("lesson-editor-run", "Run lesson"))).clicked() {
                        actions.push(EditorAction::RunFromStart { lesson: self.build_lesson(), base_dir: self.model_base.clone() });
                    }
                });

                // Overwrite confirmation banner.
                if let Some(target) = self.confirm_overwrite.clone() {
                    ui.separator();
                    let name = target.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                    ui.colored_label(
                        ui.visuals().warn_fg_color,
                        i18n.f("lesson-editor-confirm-overwrite", "Overwrite { $name }?", &[("name", &name)]),
                    );
                    ui.horizontal(|ui| {
                        if ui.button(i18n.t("lesson-editor-overwrite", "Overwrite")).clicked() {
                            self.confirm_overwrite = None;
                            actions.push(EditorAction::Save {
                                group: non_empty(&self.group),
                                name: self.file_name.trim().to_string(),
                                lesson: self.build_lesson(),
                            });
                        }
                        if ui.button(i18n.t("cancel", "Cancel")).clicked() {
                            self.confirm_overwrite = None;
                        }
                    });
                }

                // Delete confirmation banner.
                if self.confirm_delete {
                    if let Some(path) = self.loaded_path.clone() {
                        ui.separator();
                        let name = path.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                        ui.colored_label(
                            ui.visuals().error_fg_color,
                            i18n.f("lesson-editor-confirm-delete", "Delete { $name }?", &[("name", &name)]),
                        );
                        ui.horizontal(|ui| {
                            if ui.button(i18n.t("lesson-editor-delete", "Delete")).clicked() {
                                self.confirm_delete = false;
                                actions.push(EditorAction::Delete(path));
                            }
                            if ui.button(i18n.t("cancel", "Cancel")).clicked() {
                                self.confirm_delete = false;
                            }
                        });
                    } else {
                        self.confirm_delete = false;
                    }
                }

                ui.separator();

                // Lesson header: title, about, chapter, file name.
                egui::Grid::new("lesson_editor_header").num_columns(2).spacing([8.0, 4.0]).show(ui, |ui| {
                    ui.label(i18n.t("lesson-editor-lesson-title", "Title"));
                    editor_focus |= ui.add(egui::TextEdit::singleline(&mut self.title).desired_width(f32::INFINITY)).has_focus();
                    ui.end_row();

                    ui.label(i18n.t("lesson-editor-about", "About"));
                    editor_focus |= ui.add(egui::TextEdit::singleline(&mut self.about).desired_width(f32::INFINITY)).has_focus();
                    ui.end_row();

                    ui.label(i18n.t("lesson-editor-chapter", "Chapter"));
                    editor_focus |= ui
                        .add(
                            egui::TextEdit::singleline(&mut self.group)
                                .hint_text(i18n.t("lesson-editor-chapter-hint", "e.g. 01-basics/sub"))
                                .desired_width(f32::INFINITY),
                        )
                        .has_focus();
                    ui.end_row();

                    ui.label(i18n.t("lesson-editor-file", "File"));
                    editor_focus |= ui
                        .add(
                            egui::TextEdit::singleline(&mut self.file_name)
                                .hint_text(i18n.t("lesson-editor-file-hint", "e.g. 04-my-lesson"))
                                .desired_width(f32::INFINITY),
                        )
                        .has_focus();
                    ui.end_row();

                    ui.label(i18n.t("lesson-editor-start-model", "Start model"));
                    ui.horizontal(|ui| {
                        if let Some(rel) = self.model.clone() {
                            let label = Path::new(&rel).file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or(rel);
                            ui.label(label);
                            if ui.add_enabled(!busy, egui::Button::new("x").small()).clicked() {
                                self.model = None;
                            }
                        } else {
                            ui.weak(i18n.t("lesson-editor-start-empty", "Empty window"));
                        }
                        let can_capture = !busy && has_model && !self.file_name.trim().is_empty();
                        if ui
                            .add_enabled(can_capture, egui::Button::new(i18n.t("lesson-editor-capture-model", "Use current")).small())
                            .on_hover_text(i18n.t("lesson-editor-capture-model-hint", "Save the open model as this lesson's starting part"))
                            .clicked()
                        {
                            actions.push(EditorAction::CaptureStartModel { group: non_empty(&self.group), name: self.file_name.trim().to_string() });
                        }
                    });
                    ui.end_row();
                });

                if self.needs_start_model_hint() {
                    ui.horizontal_wrapped(|ui| {
                        ui.colored_label(
                            ui.visuals().warn_fg_color,
                            i18n.t("lesson-editor-no-start-hint", "Lesson starts without a model: set a start model or add a New Model step."),
                        );
                        if ui.add_enabled(!busy, egui::Button::new(i18n.t("lesson-editor-add-new-model-step", "+ New model step")).small()).clicked()
                        {
                            let new_step = Step {
                                what: i18n.t("lesson-editor-new-model-what", "Create a new model.").to_string(),
                                at: vec!["file.new".into(), "menu.file".into()],
                                show: vec![Move::Key("file.new".into())],
                                done: Done { window: Some(serde_json::json!({"model": true})), model: None },
                                ..Default::default()
                            };
                            self.steps.insert(0, new_step);
                            self.select_step(self.selected + 1);
                        }
                    });
                }

                ui.separator();

                // Steps bar: select, add, delete, move left/right (ASCII glyphs guaranteed in every font).
                ui.horizontal_wrapped(|ui| {
                    ui.label(i18n.t("lesson-editor-steps", "Steps"));
                    for i in 0..self.steps.len() {
                        if ui.selectable_label(i == self.selected, format!("{}", i + 1)).clicked() && !busy {
                            self.select_step(i);
                        }
                    }
                    if ui.add_enabled(!busy, egui::Button::new("+")).on_hover_text(i18n.t("lesson-editor-step-add", "Add step")).clicked() {
                        let insert_at = self.selected + 1;
                        self.steps.insert(insert_at, Step::default());
                        self.select_step(insert_at);
                    }
                    if ui
                        .add_enabled(!busy && self.steps.len() > 1, egui::Button::new("-"))
                        .on_hover_text(i18n.t("lesson-editor-step-remove", "Remove step"))
                        .clicked()
                    {
                        self.steps.remove(self.selected);
                        self.select_step(self.selected.min(self.steps.len() - 1));
                    }
                    if ui
                        .add_enabled(!busy && self.selected > 0, egui::Button::new("<"))
                        .on_hover_text(i18n.t("lesson-editor-step-left", "Move step earlier"))
                        .clicked()
                    {
                        self.steps.swap(self.selected, self.selected - 1);
                        self.select_step(self.selected - 1);
                    }
                    if ui
                        .add_enabled(!busy && self.selected + 1 < self.steps.len(), egui::Button::new(">"))
                        .on_hover_text(i18n.t("lesson-editor-step-right", "Move step later"))
                        .clicked()
                    {
                        self.steps.swap(self.selected, self.selected + 1);
                        self.select_step(self.selected + 1);
                    }
                });

                ui.separator();

                // Step editor.
                let mut read_only = self.steps[self.selected].done.is_empty();
                let mut own = self.steps[self.selected].own;
                let mut changed_read_only = false;
                let mut remove_at: Option<usize> = None;
                let mut remove_move: Option<usize> = None;
                let mut clear_moves = false;
                let mut run_to_step = false;

                egui::ScrollArea::vertical().max_height(400.0).show(ui, |ui| {
                    let step = &mut self.steps[self.selected];
                    ui.label(i18n.t("lesson-editor-what", "What to do"));
                    editor_focus |= ui.add(egui::TextEdit::multiline(&mut step.what).desired_rows(2).desired_width(f32::INFINITY)).has_focus();

                    ui.label(i18n.t("lesson-editor-why", "Why"));
                    editor_focus |= ui.add(egui::TextEdit::multiline(&mut step.why).desired_rows(2).desired_width(f32::INFINITY)).has_focus();

                    ui.label(i18n.t("lesson-editor-hint", "Hint"));
                    editor_focus |= ui.add(egui::TextEdit::singleline(&mut step.hint).desired_width(f32::INFINITY)).has_focus();

                    ui.horizontal(|ui| {
                        if ui.checkbox(&mut read_only, i18n.t("lesson-editor-read-only", "Read-only")).changed() {
                            changed_read_only = true;
                        }
                        if ui.checkbox(&mut own, i18n.t("lesson-editor-own", "User choice")).changed() {
                            step.own = own;
                        }
                    });

                    ui.add_space(4.0);

                    // Recording & step test controls.
                    ui.horizontal_wrapped(|ui| {
                        if let Some(count) = recording_moves {
                            let n = count.to_string();
                            ui.colored_label(
                                ui.visuals().error_fg_color,
                                i18n.f("lesson-editor-recording", "Recording (actions: { $n })", &[("n", &n)]),
                            );
                            if ui.button(i18n.t("lesson-editor-stop", "Stop")).clicked() {
                                actions.push(EditorAction::StopRecord);
                            }
                            if ui.button(i18n.t("lesson-editor-rollback", "Rollback")).clicked() {
                                actions.push(EditorAction::RollbackRecord);
                            }
                        } else {
                            if ui
                                .add_enabled(!busy, egui::Button::new(i18n.t("lesson-editor-seek-step", "Go to step")))
                                .on_hover_text(i18n.t("lesson-editor-seek-step-hint", "Replay previous steps so the window is ready for this step"))
                                .clicked()
                            {
                                run_to_step = true;
                            }
                            if ui.add_enabled(!busy, egui::Button::new(i18n.t("lesson-editor-record", "Record step"))).clicked() {
                                actions.push(EditorAction::StartRecord);
                            }
                            let can_test = !busy && !step.show.is_empty() && self.show_error.is_none() && self.done_error.is_none();
                            if ui.add_enabled(can_test, egui::Button::new(i18n.t("lesson-editor-test-step", "Test step"))).clicked() {
                                actions.push(EditorAction::TestStep(step.clone()));
                            }
                        }
                    });

                    if changed_read_only {
                        if read_only {
                            step.done = Done::default();
                            self.done_text.clear();
                            self.done_error = None;
                        } else {
                            self.done_text = "{\n  \"window\": {}\n}".into();
                            step.done = Done { window: Some(serde_json::json!({})), model: None };
                            self.done_error = None;
                        }
                    }

                    ui.separator();

                    // Human-readable Highlight section with interactive "Pick on screen".
                    ui.horizontal_wrapped(|ui| {
                        ui.strong(i18n.t("lesson-editor-highlight", "Highlight"));
                        if picking_place {
                            ui.colored_label(ui.visuals().warn_fg_color, i18n.t("lesson-editor-picking-place", "Click a button or menu…"));
                            if ui.button(i18n.t("cancel", "Cancel")).clicked() {
                                actions.push(EditorAction::CancelPickPlace);
                            }
                        } else if ui.add_enabled(!busy, egui::Button::new(i18n.t("lesson-editor-pick-place", "Pick on screen"))).clicked() {
                            actions.push(EditorAction::StartPickPlace);
                        }
                    });
                    if step.at.is_empty() {
                        ui.weak(i18n.t("lesson-editor-highlight-empty", "None — filled on record or via Pick on screen"));
                    } else {
                        ui.horizontal_wrapped(|ui| {
                            for (idx, place) in step.at.iter().enumerate() {
                                let label = place_label(i18n, place);
                                if ui.small_button(format!("{label}  x")).clicked() && !busy {
                                    remove_at = Some(idx);
                                }
                            }
                        });
                    }

                    ui.add_space(4.0);

                    // Human-readable Recorded Actions list ("What the hand will show").
                    ui.horizontal(|ui| {
                        ui.strong(i18n.t("lesson-editor-actions", "Recorded actions"));
                        if !step.show.is_empty() && ui.add_enabled(!busy, egui::Button::new(i18n.t("lesson-editor-clear", "Clear")).small()).clicked()
                        {
                            clear_moves = true;
                        }
                    });
                    if step.show.is_empty() {
                        ui.weak(i18n.t("lesson-editor-actions-empty", "None — press Record step and perform the action"));
                    } else {
                        for (idx, m) in step.show.iter().enumerate() {
                            ui.horizontal(|ui| {
                                ui.label(format!("{}. {}", idx + 1, move_label(i18n, m)));
                                if ui.add_enabled(!busy, egui::Button::new("x").small()).clicked() {
                                    remove_move = Some(idx);
                                }
                            });
                        }
                    }

                    ui.add_space(4.0);

                    // Human-readable Completion summary.
                    ui.strong(i18n.t("lesson-editor-completion", "Step completes when"));
                    ui.label(done_summary(i18n, &step.done));

                    ui.add_space(4.0);

                    // Advanced raw JSON section, collapsed by default.
                    egui::CollapsingHeader::new(i18n.t("lesson-editor-advanced", "Advanced (JSON)"))
                        .id_salt("lesson_editor_details")
                        .default_open(false)
                        .show(ui, |ui| {
                            ui.label(i18n.t("lesson-editor-at", "at"));
                            let r_at = ui.add(egui::TextEdit::singleline(&mut self.at_text).desired_width(f32::INFINITY));
                            editor_focus |= r_at.has_focus();
                            if r_at.changed() {
                                step.at = self.at_text.split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).collect();
                            }

                            ui.label(i18n.t("lesson-editor-show", "show"));
                            let r_show =
                                ui.add(egui::TextEdit::multiline(&mut self.show_text).code_editor().desired_rows(3).desired_width(f32::INFINITY));
                            editor_focus |= r_show.has_focus();
                            if r_show.changed() {
                                let t = self.show_text.trim();
                                if t.is_empty() {
                                    step.show.clear();
                                    self.show_error = None;
                                } else {
                                    match serde_json::from_str::<Vec<Move>>(t) {
                                        Ok(moves) => {
                                            step.show = moves;
                                            self.show_error = None;
                                        }
                                        Err(e) => self.show_error = Some(e.to_string()),
                                    }
                                }
                            }

                            if !read_only {
                                ui.label(i18n.t("lesson-editor-done", "done"));
                                let r_done =
                                    ui.add(egui::TextEdit::multiline(&mut self.done_text).code_editor().desired_rows(3).desired_width(f32::INFINITY));
                                editor_focus |= r_done.has_focus();
                                if r_done.changed() {
                                    let t = self.done_text.trim();
                                    if t.is_empty() {
                                        step.done = Done::default();
                                        self.done_error = None;
                                    } else {
                                        match serde_json::from_str::<Done>(t) {
                                            Ok(done) => {
                                                step.done = done;
                                                self.done_error = None;
                                            }
                                            Err(e) => self.done_error = Some(e.to_string()),
                                        }
                                    }
                                }
                            }
                        });
                });

                if let Some(idx) = remove_at {
                    self.steps[self.selected].at.remove(idx);
                    self.sync_step_buffers();
                }
                if clear_moves {
                    self.steps[self.selected].show.clear();
                    self.sync_step_buffers();
                } else if let Some(idx) = remove_move {
                    self.steps[self.selected].show.remove(idx);
                    self.sync_step_buffers();
                }
                if run_to_step {
                    actions.push(EditorAction::RunToStep { lesson: self.build_lesson(), base_dir: self.model_base.clone(), target: self.selected });
                }

                ui.separator();

                // Live validation & status footer.
                if let Some(err) = self.validation_error_text(i18n) {
                    ui.colored_label(ui.visuals().error_fg_color, err);
                } else {
                    ui.weak(i18n.t("lesson-editor-valid", "Lesson is valid"));
                }
                if let Some((is_err, msg)) = &self.status {
                    if *is_err {
                        ui.colored_label(ui.visuals().error_fg_color, msg);
                    } else {
                        ui.label(msg);
                    }
                }
            });

        self.open = open;
        self.rect = resp.map(|r| r.response.rect);
        self.has_focus = editor_focus;
        actions
    }

    fn request_save(&mut self, folder: Option<&Path>, actions: &mut Vec<EditorAction>) {
        let Some(dir) = folder else {
            self.set_status(true, "lessons folder is unavailable");
            return;
        };
        let group = non_empty(&self.group);
        let name = self.file_name.trim().to_string();
        match lessons::path_for(dir, group.as_deref(), &name) {
            Ok(target) => {
                if target.exists() && self.loaded_path.as_ref() != Some(&target) {
                    self.confirm_overwrite = Some(target);
                    self.confirm_delete = false;
                } else {
                    self.confirm_overwrite = None;
                    actions.push(EditorAction::Save { group, name, lesson: self.build_lesson() });
                }
            }
            Err(e) => self.set_status(true, e),
        }
    }
}

fn non_empty(s: &str) -> Option<String> {
    let t = s.trim();
    (!t.is_empty()).then(|| t.to_string())
}

/// Localized human-readable label for a UI place or action name used in `at` / `show`.
fn place_label(i18n: &I18n, name: &str) -> String {
    if let Some(a) = ACTIONS.iter().find(|a| a.name == name) {
        return i18n.label(a.act).to_string();
    }
    match name {
        "menu.file" => i18n.f("lesson-editor-place-menu", "Menu \"{ $name }\"", &[("name", i18n.t("menu-file", "File"))]),
        "menu.edit" => i18n.f("lesson-editor-place-menu", "Menu \"{ $name }\"", &[("name", i18n.t("menu-edit", "Edit"))]),
        "menu.view" => i18n.f("lesson-editor-place-menu", "Menu \"{ $name }\"", &[("name", i18n.t("menu-view", "View"))]),
        "menu.sketch" => i18n.f("lesson-editor-place-menu", "Menu \"{ $name }\"", &[("name", i18n.t("menu-sketch", "Sketch"))]),
        "menu.help" => i18n.f("lesson-editor-place-menu", "Menu \"{ $name }\"", &[("name", i18n.t("menu-help", "Help"))]),
        "toolbar.material" => i18n.t("lesson-editor-place-material", "Material list").to_string(),
        "toolbar.material.sheet" => i18n.t("lesson-editor-place-material-sheet", "Sheet material").to_string(),
        "toolbar.rule" => i18n.t("lesson-editor-place-rule", "Rule list").to_string(),
        "toolbar.rule.sheet" => i18n.t("lesson-editor-place-rule-sheet", "Sheet rule").to_string(),
        "view" => i18n.t("lesson-editor-place-view", "Viewport").to_string(),
        "sketch.done" => i18n.t("lesson-editor-place-sketch-done", "Finish sketch").to_string(),
        "form.ok" => i18n.t("ok", "OK").to_string(),
        "pattern.count" => i18n.t("lesson-editor-place-pattern-count", "Pattern count").to_string(),
        "pattern.select" => i18n.t("lesson-editor-place-pattern-select", "Select elements").to_string(),
        "pattern.done" => i18n.t("done", "Done").to_string(),
        _ => name.to_string(),
    }
}

/// Localized human-readable description of a single recorded [`Move`].
fn move_label(i18n: &I18n, m: &Move) -> String {
    match m {
        Move::Click(name) => i18n.f("lesson-editor-move-click", "Click: { $place }", &[("place", &place_label(i18n, name))]),
        Move::Point(name) => i18n.f("lesson-editor-move-point", "Point at: { $place }", &[("place", &place_label(i18n, name))]),
        Move::Key(name) => {
            let key = match name.as_str() {
                "enter" => "Enter".to_string(),
                "escape" => "Esc".to_string(),
                "select_all" => "Ctrl+A".to_string(),
                _ => place_label(i18n, name),
            };
            i18n.f("lesson-editor-move-key", "Key: { $key }", &[("key", &key)])
        }
        Move::Type(text) => i18n.f("lesson-editor-move-type", "Type: \"{ $text }\"", &[("text", text)]),
        Move::Sketch([x, y]) => {
            let pos = format!("{x:.2}, {y:.2}");
            i18n.f("lesson-editor-move-sketch", "Click in sketch ({ $pos })", &[("pos", &pos)])
        }
        Move::SketchMm([x, y]) => {
            let pos = format!("{x:.1}, {y:.1} mm");
            i18n.f("lesson-editor-move-sketch", "Click in sketch ({ $pos })", &[("pos", &pos)])
        }
        Move::Curve(kind) => {
            if kind == "circle" {
                i18n.t("lesson-editor-move-circle", "Click circle in sketch").to_string()
            } else {
                i18n.t("lesson-editor-move-line", "Click line in sketch").to_string()
            }
        }
        Move::Put { level, element } => {
            let name = element.get("name").and_then(serde_json::Value::as_str).unwrap_or("…");
            if level == "rule" {
                i18n.f("lesson-editor-move-put-rule", "Save rule: { $name }", &[("name", name)])
            } else {
                i18n.f("lesson-editor-move-put-material", "Save material: { $name }", &[("name", name)])
            }
        }
    }
}

/// Localized human-readable summary of a [`Done`] condition.
fn done_summary(i18n: &I18n, done: &Done) -> String {
    if done.is_empty() {
        return i18n.t("lesson-editor-done-read", "Read-only step (learner presses Next)").to_string();
    }
    let mut parts: Vec<String> = Vec::new();
    if let Some(model) = &done.model
        && let Some(features) = model.get("features").and_then(serde_json::Value::as_array)
    {
        for f in features {
            let Some(op) = f.get("op").and_then(serde_json::Value::as_str) else { continue };
            if op == "sketch"
                && let Some(sk) = f.get("sketch").and_then(serde_json::Value::as_object)
            {
                for (k, v) in sk {
                    let count = v.get("at_least").and_then(serde_json::Value::as_u64).unwrap_or(1).to_string();
                    let kind = match k.as_str() {
                        "lines" => i18n.t("lesson-editor-kind-lines", "lines"),
                        "circles" => i18n.t("lesson-editor-kind-circles", "circles"),
                        "arcs" => i18n.t("lesson-editor-kind-arcs", "arcs"),
                        "patterns" => i18n.t("lesson-editor-kind-patterns", "patterns"),
                        "dimensions" => i18n.t("lesson-editor-kind-dimensions", "dimensions"),
                        _ => k.as_str(),
                    };
                    parts.push(i18n.f("lesson-editor-done-sketch-items", "Sketch has { $kind }: { $n }+", &[("kind", kind), ("n", &count)]));
                }
            } else {
                parts.push(i18n.f("lesson-editor-done-feature", "Model has feature: { $op }", &[("op", op)]));
            }
        }
    }
    if let Some(win) = done.window.as_ref().and_then(serde_json::Value::as_object) {
        for (k, v) in win {
            let text = match (k.as_str(), v) {
                ("model", serde_json::Value::Bool(true)) => i18n.t("lesson-editor-done-model", "Model is open").to_string(),
                ("sketch", serde_json::Value::Bool(true)) => i18n.t("lesson-editor-done-sketch", "Sketch is open").to_string(),
                ("picking", serde_json::Value::String(_)) => i18n.t("lesson-editor-done-picking", "Picking plane or face").to_string(),
                ("sheet_rule", serde_json::Value::Bool(true)) => i18n.t("lesson-editor-done-sheet-rule", "Sheet rule is selected").to_string(),
                ("saved", serde_json::Value::Bool(true)) => i18n.t("lesson-editor-done-saved", "Model is saved").to_string(),
                ("project_safe" | "project", serde_json::Value::Bool(true)) => i18n.t("lesson-editor-done-project", "Project is open").to_string(),
                ("table", serde_json::Value::String(_)) => i18n.t("lesson-editor-done-table", "Table window is open").to_string(),
                ("own_materials", _) => i18n.t("lesson-editor-done-material", "Material added to library").to_string(),
                ("own_rules", _) => i18n.t("lesson-editor-done-rule", "Rule added to library").to_string(),
                ("pattern_menu", serde_json::Value::Bool(true)) => i18n.t("lesson-editor-done-pattern-menu", "Pattern menu is open").to_string(),
                ("pattern_picked", serde_json::Value::Bool(true)) => {
                    i18n.t("lesson-editor-done-pattern-picked", "Pattern elements selected").to_string()
                }
                ("form", serde_json::Value::Bool(true)) => i18n.t("lesson-editor-done-form", "Feature form is open").to_string(),
                _ => format!("{k} = {v}"),
            };
            parts.push(text);
        }
    }
    if parts.is_empty() { i18n.t("lesson-editor-done-custom", "Custom condition (see Advanced)").to_string() } else { parts.join(" · ") }
}

/// Renders the hierarchical `lessons/` tree inside the editor's "Open" menu, returning the index
/// of the clicked lesson.
fn open_tree(ui: &mut egui::Ui, all: &[lessons::Read], prefix: Option<&str>) -> Option<usize> {
    let mut chosen = None;
    for (k, item) in all.iter().enumerate() {
        if item.group.as_deref() != prefix {
            continue;
        }
        if let Ok(lesson) = &item.lesson
            && ui.button(&lesson.title).clicked()
        {
            chosen = Some(k);
        }
    }
    for (name, path) in lessons::subgroups(all.iter().filter_map(|r| r.group.as_deref()), prefix) {
        ui.menu_button(&name, |ui| {
            if let Some(idx) = open_tree(ui, all, Some(&path)) {
                chosen = Some(idx);
            }
        });
    }
    chosen
}
