//! Floating lesson editor window in `datum-view` (D173, D230).
//! Allows creating, opening, editing, recording, testing, saving, and deleting `datum-lesson/1`
//! lessons inside nested `lessons/` chapters.

use std::path::{Path, PathBuf};

use crate::i18n::I18n;
use crate::lessons::{self, Done, Lesson, Move, RecordedStep, Step};

/// Actions emitted by [`LessonEditor::show`] for [`crate::app::Viewer`] to execute.
pub enum EditorAction {
    Save { group: Option<String>, name: String, lesson: Lesson },
    Delete(PathBuf),
    StartRecord,
    StopRecord,
    RollbackRecord,
    TestStep(Step),
    RunFromStart(Lesson),
}

/// State of the floating lesson editor window.
pub struct LessonEditor {
    pub open: bool,
    pub title: String,
    pub about: String,
    pub group: String,
    pub file_name: String,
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
    /// Last rendered window rect so clicks inside the editor are ignored during step recording.
    pub rect: Option<egui::Rect>,
}

impl Default for LessonEditor {
    fn default() -> Self {
        let mut ed = Self {
            open: false,
            title: String::new(),
            about: String::new(),
            group: String::new(),
            file_name: String::new(),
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

    /// Records the outcome of saving, deleting, or testing a step.
    pub fn set_status(&mut self, is_error: bool, message: impl Into<String>) {
        self.status = Some((is_error, message.into()));
    }

    /// Marks the lesson as saved at `path`.
    pub fn mark_saved(&mut self, path: PathBuf, message: String) {
        self.loaded_path = Some(path);
        self.confirm_overwrite = None;
        self.set_status(false, message);
    }

    /// Builds a [`Lesson`] from the current editor fields.
    pub fn build_lesson(&self) -> Lesson {
        Lesson::new(self.title.trim(), self.about.trim(), self.steps.clone())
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
        self.build_lesson().check().err()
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
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        i18n: &I18n,
        all_lessons: &[lessons::Read],
        recording_moves: Option<usize>,
        testing: bool,
        folder: Option<&Path>,
    ) -> Vec<EditorAction> {
        if !self.open {
            self.rect = None;
            return Vec::new();
        }
        let mut actions = Vec::new();
        let mut open = self.open;
        let is_recording = recording_moves.is_some();

        let resp = egui::Window::new(i18n.t("lesson-editor-title", "Lesson Editor"))
            .id(egui::Id::new("datum_lesson_editor"))
            .open(&mut open)
            .collapsible(true)
            .resizable(true)
            .default_pos([16.0, 64.0])
            .default_width(430.0)
            .show(ctx, |ui| {
                // Top toolbar: New, Open, Save, Delete, Run.
                ui.horizontal_wrapped(|ui| {
                    if ui.add_enabled(!is_recording && !testing, egui::Button::new(i18n.t("lesson-editor-new", "New"))).clicked() {
                        self.reset_new();
                    }
                    ui.add_enabled_ui(!is_recording && !testing, |ui| {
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
                    if ui.add_enabled(!is_recording && !testing && valid, egui::Button::new(i18n.t("lesson-editor-save", "Save"))).clicked() {
                        self.request_save(folder, &mut actions);
                    }
                    if ui
                        .add_enabled(
                            !is_recording && !testing && self.loaded_path.is_some(),
                            egui::Button::new(i18n.t("lesson-editor-delete", "Delete")),
                        )
                        .clicked()
                    {
                        self.confirm_delete = true;
                        self.confirm_overwrite = None;
                    }
                    if ui.add_enabled(!is_recording && !testing && valid, egui::Button::new(i18n.t("lesson-editor-run", "Run lesson"))).clicked() {
                        actions.push(EditorAction::RunFromStart(self.build_lesson()));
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
                    ui.add(egui::TextEdit::singleline(&mut self.title).desired_width(f32::INFINITY));
                    ui.end_row();

                    ui.label(i18n.t("lesson-editor-about", "About"));
                    ui.add(egui::TextEdit::singleline(&mut self.about).desired_width(f32::INFINITY));
                    ui.end_row();

                    ui.label(i18n.t("lesson-editor-chapter", "Chapter"));
                    ui.add(
                        egui::TextEdit::singleline(&mut self.group)
                            .hint_text(i18n.t("lesson-editor-chapter-hint", "e.g. 01-basics/sub"))
                            .desired_width(f32::INFINITY),
                    );
                    ui.end_row();

                    ui.label(i18n.t("lesson-editor-file", "File"));
                    ui.add(
                        egui::TextEdit::singleline(&mut self.file_name)
                            .hint_text(i18n.t("lesson-editor-file-hint", "e.g. 04-my-lesson"))
                            .desired_width(f32::INFINITY),
                    );
                    ui.end_row();
                });

                ui.separator();

                // Steps bar: select, add, delete, move up/down.
                ui.horizontal_wrapped(|ui| {
                    ui.label(i18n.t("lesson-editor-steps", "Steps"));
                    for i in 0..self.steps.len() {
                        if ui.selectable_label(i == self.selected, format!("{}", i + 1)).clicked() && !is_recording {
                            self.select_step(i);
                        }
                    }
                    if ui.add_enabled(!is_recording && !testing, egui::Button::new("+")).clicked() {
                        let insert_at = self.selected + 1;
                        self.steps.insert(insert_at, Step::default());
                        self.select_step(insert_at);
                    }
                    if ui.add_enabled(!is_recording && !testing && self.steps.len() > 1, egui::Button::new("−")).clicked() {
                        self.steps.remove(self.selected);
                        self.select_step(self.selected.min(self.steps.len() - 1));
                    }
                    if ui.add_enabled(!is_recording && !testing && self.selected > 0, egui::Button::new("↑")).clicked() {
                        self.steps.swap(self.selected, self.selected - 1);
                        self.select_step(self.selected - 1);
                    }
                    if ui.add_enabled(!is_recording && !testing && self.selected + 1 < self.steps.len(), egui::Button::new("↓")).clicked() {
                        self.steps.swap(self.selected, self.selected + 1);
                        self.select_step(self.selected + 1);
                    }
                });

                ui.separator();

                // Step editor.
                let mut read_only = self.steps[self.selected].done.is_empty();
                let mut own = self.steps[self.selected].own;
                let mut changed_read_only = false;

                egui::ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
                    let step = &mut self.steps[self.selected];
                    ui.label(i18n.t("lesson-editor-what", "What to do"));
                    ui.add(egui::TextEdit::multiline(&mut step.what).desired_rows(2).desired_width(f32::INFINITY));

                    ui.label(i18n.t("lesson-editor-why", "Why"));
                    ui.add(egui::TextEdit::multiline(&mut step.why).desired_rows(2).desired_width(f32::INFINITY));

                    ui.label(i18n.t("lesson-editor-hint", "Hint"));
                    ui.add(egui::TextEdit::singleline(&mut step.hint).desired_width(f32::INFINITY));

                    ui.horizontal(|ui| {
                        if ui.checkbox(&mut read_only, i18n.t("lesson-editor-read-only", "Read-only")).changed() {
                            changed_read_only = true;
                        }
                        if ui.checkbox(&mut own, i18n.t("lesson-editor-own", "User choice (own)")).changed() {
                            step.own = own;
                        }
                    });

                    // Recording & step test controls.
                    ui.horizontal_wrapped(|ui| {
                        if let Some(count) = recording_moves {
                            let n = count.to_string();
                            ui.colored_label(
                                ui.visuals().error_fg_color,
                                i18n.f("lesson-editor-recording", "Recording (moves: { $n })", &[("n", &n)]),
                            );
                            if ui.button(i18n.t("lesson-editor-stop", "Stop")).clicked() {
                                actions.push(EditorAction::StopRecord);
                            }
                            if ui.button(i18n.t("lesson-editor-rollback", "Rollback")).clicked() {
                                actions.push(EditorAction::RollbackRecord);
                            }
                        } else {
                            if ui.add_enabled(!testing, egui::Button::new(i18n.t("lesson-editor-record", "Record step"))).clicked() {
                                actions.push(EditorAction::StartRecord);
                            }
                            let can_test = !testing && !step.show.is_empty() && self.show_error.is_none() && self.done_error.is_none();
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

                    // Advanced fields: at, show, done.
                    egui::CollapsingHeader::new(i18n.t("lesson-editor-details", "at / show / done"))
                        .id_salt("lesson_editor_details")
                        .default_open(true)
                        .show(ui, |ui| {
                            ui.label(i18n.t("lesson-editor-at", "Highlight (at)"));
                            if ui.add(egui::TextEdit::singleline(&mut self.at_text).desired_width(f32::INFINITY)).changed() {
                                step.at = self.at_text.split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).collect();
                            }

                            ui.label(i18n.t("lesson-editor-show", "Moves (show)"));
                            if ui
                                .add(egui::TextEdit::multiline(&mut self.show_text).code_editor().desired_rows(3).desired_width(f32::INFINITY))
                                .changed()
                            {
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
                                ui.label(i18n.t("lesson-editor-done", "Condition (done)"));
                                if ui
                                    .add(egui::TextEdit::multiline(&mut self.done_text).code_editor().desired_rows(3).desired_width(f32::INFINITY))
                                    .changed()
                                {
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

                ui.separator();

                // Live validation & status footer.
                if let Some(err) = self.validation_error() {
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
