use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use datum_drawing::rich_text::{ParagraphListKind, RichText, TextBlock, TextParagraph};
use datum_drawing::sheet::{DimensionArrow, DimensionStyle, StandardTemplate, Strokes, TableTemplate};
use datum_model::drawing::{edited_standard, resolve_standard, updated_parent};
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
    TitleBlock(String),
    Standard(String),
    Library(String),
}

impl TableTarget {
    fn label(&self, i18n: &I18n) -> String {
        match self {
            Self::TitleBlock(name) => name.clone(),
            Self::Standard(name) => format!("[{}] {name}", i18n.t("drawing-settings-standard-tag", "Standard")),
            Self::Library(name) => format!("[{}] {name}", i18n.t("drawing-settings-lib-tag", "Lib")),
        }
    }
}

struct ParentUpdate {
    element: serde_json::Value,
    changes: Vec<String>,
    before: StandardTemplate,
}

pub(super) struct DrawingSettings {
    project: Option<PathBuf>,
    library: Library,
    selected: usize,
    section: DrawingSettingsSection,
    save_scope: SaveScope,
    name: String,
    selected_strokes: Option<Strokes>,
    parent_update: Option<ParentUpdate>,
    strokes: Strokes,
    dimensions: DimensionStyle,
    title_blocks: BTreeMap<String, TableTemplate>,
    tables: BTreeMap<String, TableTemplate>,
    table_library: Library,
    custom_table: Option<TableTemplate>,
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
                selected_strokes: None,
                parent_update: None,
                strokes: Strokes { thick: 0.0, thin: 0.0 },
                dimensions: DimensionStyle::default(),
                title_blocks: BTreeMap::new(),
                tables: BTreeMap::new(),
                table_library: library::load("table", project),
                custom_table: None,
                table_target: TableTarget::TitleBlock(String::new()),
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
            settings.select(selected, false);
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
            state.select(selected, false);
        }
        ui.horizontal(|ui| {
            ui.selectable_value(&mut state.section, DrawingSettingsSection::Parameters, i18n.t("drawing-settings-sec-params", "Parameters"));
            ui.selectable_value(&mut state.section, DrawingSettingsSection::Tables, i18n.t("drawing-settings-sec-tables", "Tables and title block"));
            ui.selectable_value(&mut state.section, DrawingSettingsSection::Text, i18n.t("drawing-settings-sec-text", "Text and notes"));
        });
        ui.separator();

        let mut accept_parent = false;
        match state.section {
            DrawingSettingsSection::Parameters => {
                let selected = &state.library.entries[state.selected];
                let (parent, base) = if state.name.trim() != selected.name() {
                    (Some(selected.name()), state.selected_strokes)
                } else {
                    let accepted = &selected.element["parent"]["template"];
                    (accepted["name"].as_str(), serde_json::from_value(accepted["strokes_mm"].clone()).ok())
                };
                if let Some(parent) = parent {
                    ui.label(format!("{} · {parent}", i18n.t("drawing-settings-parent", "Parent standard")));
                }
                if let Some(update) = &state.parent_update {
                    ui.label(i18n.t("drawing-settings-parent-available", "Parent standard changes"));
                    egui::ScrollArea::vertical().id_salt("parent-change-list").max_height(132.0).show(ui, |ui| {
                        for change in &update.changes {
                            ui.label(change);
                        }
                    });
                    let before = &update.before;
                    let unchanged = state.name.trim() == before.name
                        && state.strokes == before.strokes_mm
                        && state.dimensions == before.dimensions
                        && state.tables == before.tables
                        && state.title_blocks == before.title_blocks;
                    accept_parent =
                        ui.add_enabled(unchanged, egui::Button::new(i18n.t("drawing-settings-parent-update", "Update parent in standard"))).clicked();
                    if !unchanged {
                        ui.weak(i18n.t("drawing-settings-parent-dirty", "Save your standard edits before updating its parent."));
                    }
                }
                egui::Grid::new("drawing-standard-settings").show(ui, |ui| {
                    for (label, width, inherited) in [
                        (i18n.t("drawing-settings-thick", "Main line, mm"), &mut state.strokes.thick, base.map(|s| s.thick)),
                        (i18n.t("drawing-settings-thin", "Thin line, mm"), &mut state.strokes.thin, base.map(|s| s.thin)),
                    ] {
                        ui.label(label);
                        ui.add(egui::DragValue::new(width).speed(0.01).min_decimals(2));
                        if let Some(value) = inherited
                            && *width != value
                            && ui.small_button(i18n.t("drawing-settings-inherit", "Inherit")).clicked()
                        {
                            *width = value;
                        }
                        ui.end_row();
                    }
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
                    egui::ComboBox::from_id_salt("drawing-table-select").selected_text(state.table_target.label(i18n)).show_ui(ui, |ui| {
                        let forms = state.title_blocks.keys().cloned().map(TableTarget::TitleBlock);
                        let tables = state.tables.keys().cloned().map(TableTarget::Standard);
                        for target in forms.chain(tables) {
                            if ui.selectable_label(state.table_target == target, target.label(i18n)).clicked() {
                                state.save_table_name = match &target {
                                    TableTarget::TitleBlock(name) | TableTarget::Standard(name) | TableTarget::Library(name) => name.clone(),
                                };
                                state.table_target = target;
                                state.custom_table = None;
                                state.table_designer = TableDesignerState::default();
                            }
                        }
                        for entry in &state.table_library.entries {
                            let target = TableTarget::Library(entry.name().to_owned());
                            if ui.selectable_label(state.table_target == target, target.label(i18n)).clicked()
                                && let Ok(tpl) = serde_json::from_value::<TableTemplate>(entry.element["table"].clone())
                            {
                                state.table_target = target;
                                state.custom_table = Some(tpl);
                                state.save_table_name = entry.name().to_owned();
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
                        state.custom_table = Some(tpl);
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
                        TableTarget::TitleBlock(name) => state.title_blocks.get(name),
                        TableTarget::Standard(name) => state.tables.get(name),
                        TableTarget::Library(_) => state.custom_table.as_ref(),
                    };
                    let can_save = !save_name.is_empty() && active_tpl.is_some();
                    if ui
                        .add_enabled(
                            can_save && !state.tables.contains_key(&save_name),
                            egui::Button::new(i18n.t("drawing-settings-table-include", "Add to standard")),
                        )
                        .clicked()
                        && let Some(tpl) = active_tpl
                    {
                        state.tables.insert(save_name.clone(), tpl.clone());
                        state.table_target = TableTarget::Standard(save_name);
                        state.custom_table = None;
                        state.result = None;
                    } else if ui.add_enabled(can_save, egui::Button::new(i18n.t("drawing-settings-table-save", "Save to library"))).clicked()
                        && let Some(tpl) = active_tpl.cloned()
                    {
                        let target_project = (state.save_scope == SaveScope::Project).then_some(state.project.as_deref()).flatten();
                        let overwrite = state.table_library.get(&save_name);
                        let element = json!({ "name": save_name, "table": tpl });
                        let res = library::save_element("table", &element, overwrite, target_project);
                        if res.is_ok() {
                            state.table_library = library::load("table", state.project.as_deref());
                            state.table_target = TableTarget::Library(save_name);
                            state.custom_table = Some(tpl);
                        }
                        state.result = Some(res);
                    }
                });

                ui.separator();
                let table = match &state.table_target {
                    TableTarget::TitleBlock(name) => state.title_blocks.get_mut(name),
                    TableTarget::Standard(name) => {
                        ui.weak(i18n.t("drawing-settings-table-included", "Save the standard to keep this table with it."));
                        state.tables.get_mut(name)
                    }
                    TableTarget::Library(_) => state.custom_table.as_mut(),
                };
                if let Some(table) = table {
                    show_table_designer(ui, &mut state.table_designer, table, state.strokes, i18n);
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
        if save.clicked() || accept_parent {
            let standard = if let Some(update) = state.parent_update.as_ref().filter(|_| accept_parent) {
                Ok(update.element.clone())
            } else {
                resolve_standard(&entry.element).and_then(|mut edited| {
                    edited.name = name.to_owned();
                    edited.strokes_mm = state.strokes;
                    edited.dimensions = state.dimensions;
                    edited.title_blocks.clone_from(&state.title_blocks);
                    edited.tables.clone_from(&state.tables);
                    edited_standard(&entry.element, edited)
                })
            };
            let result = standard.and_then(|element| library::save_drawing_settings(&element, overwrite.then_some(entry), state.project.as_deref()));
            if result.is_ok() {
                state.library = library::load("drawing", state.project.as_deref());
                if let Some(index) = state.library.entries.iter().position(|entry| entry.name() == name) {
                    state.select(index, true);
                }
                saved = true;
            }
            if !saved || state.result.is_none() {
                state.result = Some(result);
            }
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

    fn select(&mut self, index: usize, preserve_library_draft: bool) {
        self.selected = index;
        self.result = None;
        self.parent_update = None;
        if let Some(entry) = self.library.entries.get(index) {
            self.name = match entry.source {
                Source::BuiltIn => String::new(),
                _ => entry.name().to_owned(),
            };
            let template = match resolve_standard(&entry.element) {
                Ok(template) => template,
                Err(error) => {
                    self.result = Some(Err(error));
                    return;
                }
            };
            if entry.element.get("parent").is_some() {
                match updated_parent(&entry.element, &self.library) {
                    Ok(Some((element, changes))) => self.parent_update = Some(ParentUpdate { element, changes, before: template.clone() }),
                    Ok(None) => {}
                    Err(error) => self.result = Some(Err(error)),
                }
            }
            self.dimensions = template.dimensions;
            self.selected_strokes = Some(template.strokes_mm);
            self.strokes = template.strokes_mm;
            self.title_blocks = template.title_blocks;
            self.tables = template.tables;
            if preserve_library_draft && self.custom_table.is_some() {
                return;
            }
            let first = self.title_blocks.keys().next().cloned().unwrap_or_default();
            self.table_target = TableTarget::TitleBlock(first.clone());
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
