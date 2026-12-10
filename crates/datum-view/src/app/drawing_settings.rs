use std::path::{Path, PathBuf};

use datum_drawing::sheet::{DimensionArrow, DimensionStyle, Strokes};
use datum_model::library::{self, Library, Source};
use serde_json::json;

use crate::i18n::I18n;

pub(super) struct DrawingSettings {
    project: Option<PathBuf>,
    library: Library,
    selected: usize,
    name: String,
    strokes: Strokes,
    dimensions: DimensionStyle,
    result: Option<Result<PathBuf, String>>,
}

impl DrawingSettings {
    pub(super) fn show(state: &mut Option<Self>, ui: &mut egui::Ui, project: Option<&Path>, i18n: &I18n) -> bool {
        if state.as_ref().is_some_and(|state| state.project.as_deref() != project) {
            *state = None;
        }
        let state = state.get_or_insert_with(|| {
            let library = library::load("drawing", project);
            let selected = library.entries.iter().position(|entry| entry.name() == "ESKD").unwrap_or_default();
            let mut settings = Self {
                project: project.map(Path::to_path_buf),
                library,
                selected,
                name: String::new(),
                strokes: Strokes { thick: 0.0, thin: 0.0 },
                dimensions: DimensionStyle::default(),
                result: None,
            };
            settings.select(selected);
            settings
        });
        let Some(entry) = state.library.entries.get(state.selected) else {
            for error in &state.library.skipped {
                ui.colored_label(ui.visuals().error_fg_color, error);
            }
            return false;
        };
        let mut selected = state.selected;
        ui.horizontal(|ui| {
            ui.label(i18n.t("drawing-settings-standard", "Standard"));
            egui::ComboBox::from_id_salt("drawing-standard").selected_text(entry.name()).show_ui(ui, |ui| {
                for (index, entry) in state.library.entries.iter().enumerate() {
                    ui.selectable_value(&mut selected, index, entry.name());
                }
            });
        });
        if selected != state.selected {
            state.select(selected);
        }
        egui::Grid::new("drawing-standard-settings").show(ui, |ui| {
            ui.label(i18n.t("drawing-settings-thick", "Main line, mm"));
            ui.add(egui::DragValue::new(&mut state.strokes.thick).speed(0.01).min_decimals(2));
            ui.end_row();
            ui.label(i18n.t("drawing-settings-thin", "Thin line, mm"));
            ui.add(egui::DragValue::new(&mut state.strokes.thin).speed(0.01).min_decimals(2));
            ui.end_row();
            ui.label(i18n.t("drawing-settings-dimension-bold", "Bold dimension numbers"));
            ui.checkbox(&mut state.dimensions.bold, "");
            ui.end_row();
            ui.label(i18n.t("drawing-settings-arrow-length", "Arrow length, mm"));
            ui.add(egui::DragValue::new(&mut state.dimensions.arrow_length_mm).speed(0.1).min_decimals(1));
            ui.end_row();
            ui.label(i18n.t("drawing-settings-arrow-width", "Arrow width, mm"));
            ui.add(egui::DragValue::new(&mut state.dimensions.arrow_width_mm).speed(0.1).min_decimals(1));
            ui.end_row();
            ui.label(i18n.t("drawing-settings-arrow", "Arrow shape"));
            let filled = i18n.t("drawing-settings-arrow-filled", "Filled triangle");
            let outline = i18n.t("drawing-settings-arrow-outline", "Outline triangle");
            let selected = match state.dimensions.arrow {
                DimensionArrow::FilledTriangle => filled,
                DimensionArrow::OutlineTriangle => outline,
            };
            egui::ComboBox::from_id_salt("dimension-arrow").selected_text(selected).show_ui(ui, |ui| {
                ui.selectable_value(&mut state.dimensions.arrow, DimensionArrow::FilledTriangle, filled);
                ui.selectable_value(&mut state.dimensions.arrow, DimensionArrow::OutlineTriangle, outline);
            });
            ui.end_row();
            ui.label(i18n.t("drawing-settings-name", "Save under name"));
            ui.add(egui::TextEdit::singleline(&mut state.name).hint_text(i18n.t("drawing-settings-name-example", "Company standard")));
            ui.end_row();
        });
        let name = state.name.trim();
        let valid = valid_strokes(state.strokes);
        if !valid {
            ui.colored_label(
                ui.visuals().error_fg_color,
                i18n.t("drawing-settings-width-error", "Use positive widths with the thin line narrower than the main line."),
            );
        }
        let valid_dimensions = state.dimensions.valid_arrow_size();
        if !valid_dimensions {
            ui.colored_label(ui.visuals().error_fg_color, i18n.t("drawing-settings-arrow-error", "Arrow length and width must be positive."));
        }
        let entry = &state.library.entries[state.selected];
        let overwrite = name == entry.name() && entry.source != Source::BuiltIn;
        let save = ui.add_enabled(
            valid && valid_dimensions && !name.is_empty() && (overwrite || state.library.get(name).is_none()),
            egui::Button::new(i18n.t("drawing-settings-save", "Save standard")),
        );
        let mut saved = false;
        if save.clicked() {
            let mut standard = entry.element.clone();
            standard["name"] = json!(name);
            standard["strokes_mm"] = json!(state.strokes);
            standard["dimensions"] = json!(state.dimensions);
            let result = library::save_drawing_settings(&standard, overwrite.then_some(entry), state.project.as_deref());
            if result.is_ok() {
                state.library = library::load("drawing", state.project.as_deref());
                if let Some(index) = state.library.entries.iter().position(|entry| entry.name() == name) {
                    state.select(index);
                }
                saved = true;
            }
            state.result = Some(result);
        }
        match &state.result {
            Some(Ok(path)) => {
                ui.label(path.display().to_string());
            }
            Some(Err(error)) => {
                ui.colored_label(ui.visuals().error_fg_color, error);
            }
            None => {}
        }
        saved
    }

    fn select(&mut self, index: usize) {
        self.selected = index;
        self.result = None;
        if let Some(entry) = self.library.entries.get(index) {
            self.name = match entry.source {
                Source::BuiltIn => String::new(),
                _ => entry.name().to_owned(),
            };
            self.dimensions = serde_json::from_value(entry.element["dimensions"].clone()).unwrap_or_default();
            self.strokes = serde_json::from_value(entry.element["strokes_mm"].clone()).unwrap_or(Strokes { thick: 0.0, thin: 0.0 });
        }
    }
}

fn valid_strokes(strokes: Strokes) -> bool {
    strokes.thick.is_finite() && strokes.thin > 0.0 && strokes.thin < strokes.thick
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saves_and_reopens_a_company_standard() {
        let root = std::env::temp_dir().join(format!("datum-drawing-settings-{}", std::process::id()));
        let original = library::load("drawing", Some(&root)).one("ESKD").unwrap().element.clone();
        let mut standard = original.clone();
        standard["name"] = json!("СТП");
        standard["strokes_mm"] = json!({ "thick": 0.5, "thin": 0.25 });
        standard["dimensions"] = json!({ "bold": false, "arrow_length_mm": 3.0, "arrow_width_mm": 1.2, "arrow": "outline_triangle" });
        let path = library::save_drawing_settings(&standard, None, Some(&root)).unwrap();
        assert_eq!(path, root.join("library/drawing/СТП/standard.json"));
        assert!(library::save_drawing_settings(&standard, None, Some(&root)).is_err());
        assert!(root.join("library/drawing/СТП/frame.json").is_file());
        let form_path = root.join("library/drawing/СТП/title-0-form1.json");
        assert!(form_path.is_file());
        let library = library::load("drawing", Some(&root));
        assert_eq!(library.one("ESKD").unwrap().element, original);
        let entry = library.one("СТП").unwrap();
        assert_eq!(entry.element, standard);
        let form_text = std::fs::read_to_string(&form_path).unwrap().replace("Разраб.", "Разработал");
        std::fs::write(&form_path, &form_text).unwrap();
        standard["strokes_mm"]["thin"] = json!(0.2);
        standard["dimensions"]["arrow_width_mm"] = json!(1.5);
        assert_eq!(library::save_drawing_settings(&standard, Some(entry), Some(&root)).unwrap(), path);
        let template = datum_model::drawing::load_standard("СТП", Some(&root)).unwrap();
        assert_eq!(template.strokes_mm, Strokes { thick: 0.5, thin: 0.2 });
        assert_eq!(
            template.dimensions,
            DimensionStyle { bold: false, arrow_length_mm: 3.0, arrow_width_mm: 1.5, arrow: DimensionArrow::OutlineTriangle }
        );
        assert!(template.title_blocks["form1"].cells.iter().any(|cell| cell.text == "Разработал"));
        assert_eq!(std::fs::read_to_string(form_path).unwrap(), form_text);
        let legacy_path = root.join("library/drawing/legacy.json");
        standard["name"] = json!("legacy");
        let dimensions = standard.as_object_mut().unwrap().remove("dimensions").unwrap();
        library::write(&legacy_path, &standard).unwrap();
        standard["dimensions"] = dimensions;
        let library = library::load("drawing", Some(&root));
        standard["dimensions"]["bold"] = json!(true);
        library::save_drawing_settings(&standard, library.one("legacy").ok(), Some(&root)).unwrap();
        let legacy = datum_model::drawing::load_standard("legacy", Some(&root)).unwrap();
        assert_eq!(legacy.strokes_mm, template.strokes_mm);
        assert_eq!(legacy.dimensions, DimensionStyle { bold: true, ..template.dimensions });
        std::fs::remove_dir_all(root).unwrap();
    }
}
