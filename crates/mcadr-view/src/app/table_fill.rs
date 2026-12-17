//! Edit a sheet's data without changing its library template.
use std::borrow::Cow;
use std::path::PathBuf;

use mcadr_drawing::sheet::TableTemplate;
use mcadr_model::drawing::{DrawingPage, LinkedTable, TableRow, TableSource};
use serde_json::{Value, json};

use crate::i18n::I18n;

pub(super) struct Editor {
    sheet: String,
    templates: Vec<(String, TableTemplate, Option<TableSource>)>,
    selected: usize,
    source: TableSource,
    initial: Option<LinkedTable>,
    draft: Option<LinkedTable>,
}

pub(super) fn show(
    ui: &mut egui::Ui,
    editor: &mut Option<Editor>,
    pages: &[DrawingPage],
    i18n: &I18n,
    project: impl Fn() -> Option<PathBuf>,
) -> Option<Value> {
    let title = i18n.t("table-fill", "Fill table");
    if pages.iter().any(|p| p.can_fill_table) {
        ui.menu_button(title, |ui| {
            for page in pages.iter().filter(|p| p.can_fill_table) {
                if ui.button(&page.name).clicked() {
                    let mut templates = Vec::new();
                    if page.linked_table.is_none() {
                        for (name, template) in page.standard_tables.iter() {
                            if template.header_rows < template.rows_mm.len() {
                                let label = format!("[{}] {name}", i18n.t("drawing-settings-standard-tag", "Standard"));
                                templates.push((label, template.clone(), None));
                            }
                        }
                        for entry in mcadr_model::library::load("table", project().as_deref()).entries {
                            if let Ok(template) = serde_json::from_value::<TableTemplate>(entry.element["table"].clone())
                                && template.header_rows < template.rows_mm.len()
                            {
                                let source = serde_json::from_value(entry.element["source"].clone()).ok();
                                templates.push((entry.name().to_owned(), template, source));
                            }
                        }
                    }
                    *editor = Some(Editor {
                        sheet: page.name.clone(),
                        source: templates.first().and_then(|t| t.2).unwrap_or(TableSource::Parameters),
                        templates,
                        selected: 0,

                        initial: page.linked_table.clone(),
                        draft: page.linked_table.clone(),
                    });
                    ui.close();
                }
            }
        });
    }
    let state = editor.as_mut()?;
    let Some(page) = pages.iter().find(|p| p.can_fill_table && p.name == state.sheet) else {
        *editor = None;
        return None;
    };
    // Advance from placement to editing only when the worker returns the placed
    // table. A failed command leaves the draft available for correction.
    if state.initial != page.linked_table {
        if state.draft == page.linked_table || page.linked_table.is_none() {
            *editor = None;
            return None;
        }
        if state.initial == state.draft {
            state.initial = page.linked_table.clone();
            state.draft = page.linked_table.clone();
        }
    }
    let mut open = true;
    let mut command = None;
    egui::Window::new(format!("{title} — {}", state.sheet)).open(&mut open).default_width(640.0).show(ui.ctx(), |ui| {
        if state.initial != page.linked_table {
            ui.label(i18n.t("table-fill-reopen", "The table has changed. Reopen the editor."));
            return;
        }
        if let Some(table) = &mut state.draft {
            ui.label(source_label(&table.source, i18n));
            ui.horizontal(|ui| {
                if ui.add_enabled(Some(&*table) != state.initial.as_ref(), egui::Button::new(i18n.t("table-fill-apply", "Apply changes"))).clicked() {
                    command = Some(json!({"sheet":page.name, "table":table}));
                }
                if ui.button(i18n.t("table-fill-remove", "Remove table from sheet")).clicked() {
                    command = Some(json!({"sheet":page.name, "table":null}));
                }
            });
            if page.table_rows.is_empty() {
                ui.weak(i18n.t("table-fill-empty", "This source has no rows."));
            } else {
                edit_rows(ui, table, &page.table_rows, i18n);
            }
        } else if let Some((name, _, _)) = state.templates.get(state.selected) {
            egui::ComboBox::from_label(i18n.t("table-fill-template", "Template")).selected_text(name).show_ui(ui, |ui| {
                for (idx, (name, _, source)) in state.templates.iter().enumerate() {
                    if ui.selectable_value(&mut state.selected, idx, name).changed()
                        && let Some(default) = source
                    {
                        state.source = *default;
                    }
                }
            });
            egui::ComboBox::from_label(i18n.t("table-fill-source", "Source")).selected_text(source_label(&state.source, i18n)).show_ui(ui, |ui| {
                for source in [TableSource::Parameters, TableSource::Bends, TableSource::Holes] {
                    let label = source_label(&source, i18n);
                    ui.selectable_value(&mut state.source, source, label);
                }
            });
            if ui.button(i18n.t("table-fill-place", "Place on sheet")).clicked() {
                let table = LinkedTable { template: state.templates[state.selected].1.clone(), source: state.source, overrides: Default::default() };
                command = Some(json!({"sheet":page.name, "table":table}));
            }
        } else {
            ui.label(i18n.t("table-fill-create", "Save a table with a body row below the header in Settings → Drawings → Tables."));
        }
    });
    if !open {
        *editor = None;
    }
    command
}

fn source_label<'a>(source: &TableSource, i18n: &'a I18n) -> &'a str {
    match source {
        TableSource::Parameters => i18n.t("table-fill-parameters", "Parameters — name, value"),
        TableSource::Bends => i18n.t("table-fill-bends", "Bends — feature, angle, radius"),
        TableSource::Holes => i18n.t("table-fill-holes", "Holes — cut, circle, diameter, X, Y"),
    }
}

fn edit_rows(ui: &mut egui::Ui, table: &mut LinkedTable, rows: &[TableRow], i18n: &I18n) {
    let columns = table.template.columns_mm.len();
    ui.weak(i18n.t("table-fill-hint", "Edit a value to override it. Use ↺ to restore the source value."));
    egui::ScrollArea::both().show_rows(ui, ui.spacing().interact_size.y, rows.len(), |ui, range| {
        for index in range {
            let row = &rows[index];
            let original = |col: usize| row.values.get(col).map_or("", String::as_str);
            ui.push_id(&row.key, |ui| {
                ui.horizontal(|ui| {
                    ui.label((index + 1).to_string()).on_hover_text(&row.key);
                    if ui.button(i18n.t("table-fill-freeze", "Freeze row")).clicked() {
                        let values = table.overrides.entry(row.key.clone()).or_default();
                        for col in 0..columns {
                            values.entry(col).or_insert_with(|| original(col).to_owned());
                        }
                    }
                    if ui.button(i18n.t("table-fill-reset", "Reset row")).clicked() {
                        table.overrides.remove(&row.key);
                    }
                    for col in 0..columns {
                        let manual = table.overrides.get(&row.key).and_then(|values| values.get(&col));
                        let mut text = Cow::Borrowed(manual.map_or_else(|| original(col), String::as_str));
                        let overridden = manual.is_some();
                        if ui.add(egui::TextEdit::singleline(&mut text).desired_width(100.0)).changed() {
                            let text = text.into_owned();
                            table.overrides.entry(row.key.clone()).or_default().insert(col, text);
                        }
                        if ui.add_enabled(overridden, egui::Button::new("↺")).on_hover_text(original(col)).clicked()
                            && let Some(values) = table.overrides.get_mut(&row.key)
                        {
                            values.remove(&col);
                            if values.is_empty() {
                                table.overrides.remove(&row.key);
                            }
                        }
                    }
                });
            });
        }
    });
}
