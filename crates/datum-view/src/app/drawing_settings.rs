use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use datum_drawing::rich_text::{ParagraphListKind, RichText, TextBlock, TextParagraph};
use datum_drawing::sheet::{DimensionArrow, DimensionStyle, Strokes, TableTemplate};
use datum_model::library::{self, Library, Source};
use serde_json::json;

use crate::i18n::I18n;
use crate::rich_text_editor::{TextBlockEditorState, show_text_block_editor};
use crate::table_designer::{TableDesignerState, show_table_designer};

#[derive(Clone, Copy, PartialEq, Eq)]
enum DrawingSettingsSection {
    Parameters,
    Tables,
    Text,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SaveScope {
    Project,
    Program,
}

#[derive(Clone, PartialEq, Eq)]
enum TableTarget {
    Standard(String),
    Library(String),
}

pub(super) struct DrawingSettings {
    project: Option<PathBuf>,
    library: Library,
    selected: usize,
    section: DrawingSettingsSection,
    save_scope: SaveScope,
    name: String,
    strokes: Strokes,
    dimensions: DimensionStyle,
    title_blocks: BTreeMap<String, TableTemplate>,
    table_library: Library,
    custom_table: Option<(String, TableTemplate)>,
    table_target: TableTarget,
    new_table_name: String,
    save_table_name: String,
    table_designer: TableDesignerState,
    tech_req_items: Library,
    selected_tr_item: usize,
    save_tr_item_name: String,
    tech_req_templates: Library,
    selected_tr_template: usize,
    save_tr_template_name: String,
    sample_text_block: TextBlock,
    text_block_editor: TextBlockEditorState,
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
                section: DrawingSettingsSection::Parameters,
                save_scope: if project.is_some() { SaveScope::Project } else { SaveScope::Program },
                name: String::new(),
                strokes: Strokes { thick: 0.0, thin: 0.0 },
                dimensions: DimensionStyle::default(),
                title_blocks: BTreeMap::new(),
                table_library: library::load("table", project),
                custom_table: None,
                table_target: TableTarget::Standard(String::new()),
                new_table_name: String::new(),
                save_table_name: String::new(),
                table_designer: TableDesignerState::default(),
                tech_req_items: library::load("tech_req_item", project),
                selected_tr_item: 0,
                save_tr_item_name: String::new(),
                tech_req_templates: library::load("tech_req_template", project),
                selected_tr_template: 0,
                save_tr_template_name: String::new(),
                sample_text_block: default_sample_text_block(),
                text_block_editor: TextBlockEditorState::default(),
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
        ui.horizontal(|ui| {
            ui.selectable_value(&mut state.section, DrawingSettingsSection::Parameters, i18n.t("drawing-settings-sec-params", "Parameters"));
            ui.selectable_value(&mut state.section, DrawingSettingsSection::Tables, i18n.t("drawing-settings-sec-tables", "Tables and title block"));
            ui.selectable_value(&mut state.section, DrawingSettingsSection::Text, i18n.t("drawing-settings-sec-text", "Text and notes"));
        });
        ui.separator();

        match state.section {
            DrawingSettingsSection::Parameters => {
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
            }
            DrawingSettingsSection::Tables => {
                ui.horizontal_wrapped(|ui| {
                    ui.label(i18n.t("drawing-settings-table-select", "Table"));
                    let current_label = match &state.table_target {
                        TableTarget::Standard(name) => name.clone(),
                        TableTarget::Library(name) => format!("[{}] {name}", i18n.t("drawing-settings-lib-tag", "Lib")),
                    };
                    egui::ComboBox::from_id_salt("drawing-table-select").selected_text(current_label).show_ui(ui, |ui| {
                        for name in state.title_blocks.keys() {
                            if ui.selectable_label(state.table_target == TableTarget::Standard(name.clone()), name).clicked() {
                                state.table_target = TableTarget::Standard(name.clone());
                                state.custom_table = None;
                                state.save_table_name = name.clone();
                                state.table_designer = TableDesignerState::default();
                            }
                        }
                        for entry in &state.table_library.entries {
                            let name = entry.name().to_string();
                            let label = format!("[{}] {name}", i18n.t("drawing-settings-lib-tag", "Lib"));
                            if ui.selectable_label(state.table_target == TableTarget::Library(name.clone()), label).clicked()
                                && let Ok(tpl) = serde_json::from_value::<TableTemplate>(entry.element["table"].clone())
                            {
                                state.table_target = TableTarget::Library(name.clone());
                                state.custom_table = Some((name.clone(), tpl));
                                state.save_table_name = name;
                                state.table_designer = TableDesignerState::default();
                            }
                        }
                    });
                    ui.add(
                        egui::TextEdit::singleline(&mut state.new_table_name)
                            .desired_width(120.0)
                            .hint_text(i18n.t("drawing-settings-table-new-hint", "New table")),
                    );
                    let new_name = state.new_table_name.trim().to_string();
                    let can_add = !new_name.is_empty();
                    if ui.add_enabled(can_add, egui::Button::new(i18n.t("drawing-settings-table-add", "+ Create table"))).clicked() {
                        let tpl = TableTemplate {
                            columns_mm: vec![30.0, 50.0, 30.0],
                            rows_mm: vec![8.0, 8.0, 8.0],
                            header_rows: 1,
                            thin_h: Vec::new(),
                            thin_v: Vec::new(),
                            cells: Vec::new(),
                        };
                        state.table_target = TableTarget::Library(new_name.clone());
                        state.custom_table = Some((new_name.clone(), tpl));
                        state.save_table_name = new_name;
                        state.new_table_name.clear();
                        state.table_designer = TableDesignerState::default();
                    }
                });

                ui.horizontal_wrapped(|ui| {
                    show_save_scope(ui, &mut state.save_scope, state.project.is_some(), i18n);
                    ui.label(i18n.t("drawing-settings-table-save-name", "Table name"));
                    ui.add(egui::TextEdit::singleline(&mut state.save_table_name).desired_width(140.0));
                    let save_name = state.save_table_name.trim().to_string();
                    let active_tpl = match &state.table_target {
                        TableTarget::Standard(name) => state.title_blocks.get(name).cloned(),
                        TableTarget::Library(_) => state.custom_table.as_ref().map(|(_, t)| t.clone()),
                    };
                    if ui
                        .add_enabled(
                            !save_name.is_empty() && active_tpl.is_some(),
                            egui::Button::new(i18n.t("drawing-settings-table-save", "Save table")),
                        )
                        .clicked()
                        && let Some(tpl) = active_tpl
                    {
                        let target_project = (state.save_scope == SaveScope::Project).then_some(state.project.as_deref()).flatten();
                        let overwrite = state.table_library.get(&save_name);
                        let element = json!({ "name": save_name, "table": tpl });
                        let res = library::save_element("table", &element, overwrite, target_project);
                        if res.is_ok() {
                            state.table_library = library::load("table", state.project.as_deref());
                            state.table_target = TableTarget::Library(save_name.clone());
                            state.custom_table = Some((save_name, tpl));
                        }
                        state.result = Some(res);
                    }
                });

                ui.separator();
                match &state.table_target {
                    TableTarget::Standard(name) => {
                        if let Some(table) = state.title_blocks.get_mut(name) {
                            show_table_designer(ui, &mut state.table_designer, table, state.strokes, i18n);
                        }
                    }
                    TableTarget::Library(_) => {
                        if let Some((_, table)) = &mut state.custom_table {
                            show_table_designer(ui, &mut state.table_designer, table, state.strokes, i18n);
                        }
                    }
                }
            }
            DrawingSettingsSection::Text => {
                ui.horizontal_wrapped(|ui| {
                    show_save_scope(ui, &mut state.save_scope, state.project.is_some(), i18n);
                });
                // Standard technical-requirement templates.
                ui.horizontal_wrapped(|ui| {
                    ui.label(i18n.t("drawing-settings-tr-templates", "TR templates"));
                    let tpl_entries = &state.tech_req_templates.entries;
                    state.selected_tr_template = state.selected_tr_template.min(tpl_entries.len().saturating_sub(1));
                    let tpl_name = tpl_entries.get(state.selected_tr_template).map_or("", library::Entry::name);
                    egui::ComboBox::from_id_salt("tr-template-select").selected_text(tpl_name).show_ui(ui, |ui| {
                        for (idx, item) in tpl_entries.iter().enumerate() {
                            ui.selectable_value(&mut state.selected_tr_template, idx, item.name());
                        }
                    });
                    if let Some(tpl_entry) = tpl_entries.get(state.selected_tr_template)
                        && let Ok(tpl_block) = serde_json::from_value::<TextBlock>(tpl_entry.element["block"].clone())
                    {
                        if ui.button(i18n.t("drawing-settings-tr-load", "Load")).clicked() {
                            state.sample_text_block = tpl_block.clone();
                            state.text_block_editor = TextBlockEditorState::default();
                        }
                        if ui.button(i18n.t("drawing-settings-tr-append", "Append")).clicked() {
                            state.sample_text_block.paragraphs.extend(tpl_block.paragraphs);
                        }
                    }
                    ui.add(
                        egui::TextEdit::singleline(&mut state.save_tr_template_name)
                            .desired_width(130.0)
                            .hint_text(i18n.t("drawing-settings-tr-template-hint", "Template name")),
                    );
                    let tpl_save_name = state.save_tr_template_name.trim().to_string();
                    if ui
                        .add_enabled(!tpl_save_name.is_empty(), egui::Button::new(i18n.t("drawing-settings-tr-save-template", "Save template")))
                        .clicked()
                    {
                        let target_project = (state.save_scope == SaveScope::Project).then_some(state.project.as_deref()).flatten();
                        let overwrite = state.tech_req_templates.get(&tpl_save_name);
                        let element = json!({ "name": tpl_save_name, "block": state.sample_text_block });
                        let res = library::save_element("tech_req_template", &element, overwrite, target_project);
                        if res.is_ok() {
                            state.tech_req_templates = library::load("tech_req_template", state.project.as_deref());
                        }
                        state.result = Some(res);
                    }
                });

                // Standard technical-requirement items (quick insert into any position).
                ui.horizontal_wrapped(|ui| {
                    ui.label(i18n.t("drawing-settings-tr-items", "Standard items"));
                    let item_entries = &state.tech_req_items.entries;
                    state.selected_tr_item = state.selected_tr_item.min(item_entries.len().saturating_sub(1));
                    let item_name = item_entries.get(state.selected_tr_item).map_or("", library::Entry::name);
                    egui::ComboBox::from_id_salt("tr-item-select").selected_text(item_name).show_ui(ui, |ui| {
                        for (idx, item) in item_entries.iter().enumerate() {
                            ui.selectable_value(&mut state.selected_tr_item, idx, item.name());
                        }
                    });
                    if let Some(item_entry) = item_entries.get(state.selected_tr_item)
                        && let Ok(para) = serde_json::from_value::<TextParagraph>(item_entry.element["paragraph"].clone())
                    {
                        if ui.button(i18n.t("drawing-settings-tr-insert-first", "As item 1")).clicked() {
                            state.sample_text_block.paragraphs.insert(0, para.clone());
                            state.text_block_editor.selected = 0;
                        }
                        if ui.button(i18n.t("drawing-settings-tr-insert-before", "Before current")).clicked() {
                            let idx = state.text_block_editor.selected.min(state.sample_text_block.paragraphs.len());
                            state.sample_text_block.paragraphs.insert(idx, para.clone());
                            state.text_block_editor.selected = idx;
                        }
                        if ui.button(i18n.t("drawing-settings-tr-insert-after", "After current")).clicked() {
                            let idx = (state.text_block_editor.selected + 1).min(state.sample_text_block.paragraphs.len());
                            state.sample_text_block.paragraphs.insert(idx, para);
                            state.text_block_editor.selected = idx;
                        }
                    }
                    ui.add(
                        egui::TextEdit::singleline(&mut state.save_tr_item_name)
                            .desired_width(130.0)
                            .hint_text(i18n.t("drawing-settings-tr-item-hint", "Item name")),
                    );
                    let item_save_name = state.save_tr_item_name.trim().to_string();
                    if ui.add_enabled(!item_save_name.is_empty(), egui::Button::new(i18n.t("drawing-settings-tr-save-item", "Save item"))).clicked() {
                        let idx = state.text_block_editor.selected.min(state.sample_text_block.paragraphs.len().saturating_sub(1));
                        if let Some(para) = state.sample_text_block.paragraphs.get(idx) {
                            let target_project = (state.save_scope == SaveScope::Project).then_some(state.project.as_deref()).flatten();
                            let overwrite = state.tech_req_items.get(&item_save_name);
                            let element = json!({ "name": item_save_name, "paragraph": para });
                            let res = library::save_element("tech_req_item", &element, overwrite, target_project);
                            if res.is_ok() {
                                state.tech_req_items = library::load("tech_req_item", state.project.as_deref());
                            }
                            state.result = Some(res);
                        }
                    }
                });

                ui.separator();
                show_text_block_editor(ui, &mut state.text_block_editor, &mut state.sample_text_block, i18n);
            }
        }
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
            if !state.title_blocks.is_empty() {
                standard["title_blocks"] = json!(state.title_blocks);
            }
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
            self.title_blocks = serde_json::from_value(entry.element["title_blocks"].clone()).unwrap_or_default();
            let first = self.title_blocks.keys().next().cloned().unwrap_or_default();
            self.table_target = TableTarget::Standard(first.clone());
            self.custom_table = None;
            self.save_table_name = first;
            self.table_designer = TableDesignerState::default();
        }
    }
}

fn show_save_scope(ui: &mut egui::Ui, scope: &mut SaveScope, project_open: bool, i18n: &I18n) {
    if !project_open {
        *scope = SaveScope::Program;
    }
    ui.label(i18n.t("drawing-settings-scope", "Save to"));
    ui.add_enabled_ui(project_open, |ui| {
        ui.selectable_value(scope, SaveScope::Project, i18n.t("drawing-settings-scope-project", "Project"))
            .on_hover_text(i18n.t("drawing-settings-scope-project-hint", "Project library folder (library/)"));
    });
    ui.selectable_value(scope, SaveScope::Program, i18n.t("drawing-settings-scope-global", "Global"));
}

fn default_sample_text_block() -> TextBlock {
    TextBlock {
        paragraphs: vec![
            TextParagraph {
                rich: RichText::from_legacy_text("Деталь {title}: неуказанные предельные отклонения размеров ±0,1 мм."),
                list: ParagraphListKind::Numbered,
                indent_mm: 0.0,
            },
            TextParagraph {
                rich: RichText::from_legacy_text("Отверстия ⌀10 скруглить R1,5."), list: ParagraphListKind::Numbered, indent_mm: 0.0
            },
        ],
        column_width_mm: 185.0,
        align: datum_drawing::sheet::Align::Left,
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
