use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use datum_drawing::font::{DEFAULT_FONT_FAMILY, GOST_HEIGHTS_MM, Slant};
use datum_drawing::rich_text::{ParagraphListKind, RichText, TextBlock, TextParagraph};
use datum_drawing::sheet::{
    BUILTIN_LINE_TYPES, DefaultText, DimensionArrow, DimensionStyle, DrawingElement, FormatSpec, LayerAssignments, LayerStyle, Margins, Orientation,
    StandardTemplate, Strokes, TableTemplate, default_layers, format_hex_color, line_type_dash_mm, parse_hex_color,
};
use datum_model::drawing::{StandardProvenance, ValueOrigin, edited_standard, resolve_standard, updated_parent};
use datum_model::library::{self, Library, Source};
use serde_json::json;

use crate::i18n::I18n;
use crate::rich_text_editor::{TextBlockEditorState, show_text_block_editor};
use crate::table_designer::{TableDesignerState, show_table_designer};

#[derive(Clone, Copy, PartialEq, Eq)]
enum DrawingSettingsSection {
    Standard,
    SheetFrame,
    TitleBlock,
    Layers,
    Fonts,
    Dimensions,
    TechReq,
    Tables,
}

const APPEARANCE_SECTIONS: &[DrawingSettingsSection] = &[
    DrawingSettingsSection::SheetFrame,
    DrawingSettingsSection::TitleBlock,
    DrawingSettingsSection::Layers,
    DrawingSettingsSection::Fonts,
    DrawingSettingsSection::Dimensions,
    DrawingSettingsSection::TechReq,
    DrawingSettingsSection::Tables,
];

impl DrawingSettingsSection {
    fn label(self, i18n: &I18n) -> String {
        match self {
            Self::Standard => i18n.t("drawing-settings-sec-standard", "Standard & parent").to_owned(),
            Self::SheetFrame => i18n.t("drawing-settings-sec-sheet", "Sheet & frame").to_owned(),
            Self::TitleBlock => i18n.t("drawing-settings-sec-title-block", "Title block").to_owned(),
            Self::Layers => i18n.t("drawing-settings-sec-layers", "Layers & assignments").to_owned(),
            Self::Fonts => i18n.t("drawing-settings-sec-fonts", "Fonts").to_owned(),
            Self::Dimensions => i18n.t("drawing-settings-sec-dimensions", "Dimensions").to_owned(),
            Self::TechReq => i18n.t("drawing-settings-sec-text", "Text & notes").to_owned(),
            Self::Tables => i18n.t("drawing-settings-sec-tables", "Tables").to_owned(),
        }
    }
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

impl TableTarget {
    fn label(&self, i18n: &I18n) -> String {
        match self {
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
    draft: StandardTemplate,
    provenance: Option<StandardProvenance>,
    provenance_as_child: bool,
    only_overridden: bool,
    selected_title_block: String,
    new_layer_name: String,
    parent_update: Option<ParentUpdate>,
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
    fn new_state(project: Option<&Path>) -> Self {
        let library = library::load("drawing", project);
        let selected = library.entries.iter().position(|entry| entry.name() == "ESKD").unwrap_or_default();
        let mut settings = Self {
            project: project.map(Path::to_path_buf),
            library,
            selected,
            section: DrawingSettingsSection::Standard,
            save_scope: if project.is_some() { SaveScope::Project } else { SaveScope::Program },
            name: String::new(),
            draft: placeholder_template(),
            provenance: None,
            provenance_as_child: false,
            only_overridden: false,
            selected_title_block: String::new(),
            new_layer_name: String::new(),
            parent_update: None,
            table_library: library::load("table", project),
            custom_table: None,
            table_target: TableTarget::Library(String::new()),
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
    }

    pub(super) fn show(state: &mut Option<Self>, ui: &mut egui::Ui, project: Option<&Path>, i18n: &I18n) -> bool {
        if state.as_ref().is_some_and(|state| state.project.as_deref() != project) {
            *state = None;
        }
        let state = state.get_or_insert_with(|| Self::new_state(project));
        if state.library.entries.get(state.selected).is_none() {
            for error in &state.library.skipped {
                ui.colored_label(ui.visuals().error_fg_color, error);
            }
            return false;
        }

        state.refresh_provenance();
        let has_parent = state.provenance.as_ref().is_some_and(|p| p.base_template().is_some());
        if !has_parent {
            state.only_overridden = false;
        }

        let mut selected = state.selected;
        let mut save_clicked = false;

        let name_trimmed = state.name.trim().to_owned();
        let valid_strokes = valid_strokes(state.draft.strokes_mm);
        let valid_dimensions = state.draft.dimensions.valid_arrow_size();
        let valid_margins = state.draft.margins_mm.is_valid();
        let valid_text = state.draft.text.is_valid();
        let valid_chain_gap = state.draft.chain_gap_mm.is_finite() && state.draft.chain_gap_mm >= 0.0;
        let valid_layers = valid_layers(&state.draft);
        let can_save_name = !name_trimmed.is_empty()
            && ((name_trimmed == state.library.entries[state.selected].name() && state.library.entries[state.selected].source != Source::BuiltIn)
                || state.library.get(&name_trimmed).is_none());
        let all_valid = valid_strokes && valid_dimensions && valid_margins && valid_text && valid_chain_gap && valid_layers;

        ui.horizontal_wrapped(|ui| {
            ui.label(i18n.t("drawing-settings-standard", "Standard"));
            let current_name = state.library.entries[state.selected].name();
            egui::ComboBox::from_id_salt("drawing-standard").selected_text(current_name).show_ui(ui, |ui| {
                for (index, entry) in state.library.entries.iter().enumerate() {
                    ui.selectable_value(&mut selected, index, entry.name());
                }
            });
            ui.add_enabled_ui(has_parent, |ui| {
                ui.checkbox(&mut state.only_overridden, i18n.t("drawing-settings-only-overridden", "Overridden only"));
            });
            save_clicked = ui.add_enabled(all_valid && can_save_name, egui::Button::new(i18n.t("drawing-settings-save", "Save standard"))).clicked();
        });
        if selected != state.selected {
            state.select(selected, false);
        }

        if !valid_strokes {
            ui.colored_label(
                ui.visuals().error_fg_color,
                i18n.t("drawing-settings-width-error", "Use positive widths with the thin line narrower than the main line."),
            );
        }
        if !valid_dimensions {
            ui.colored_label(ui.visuals().error_fg_color, i18n.t("drawing-settings-arrow-error", "Arrow length and width must be positive."));
        }
        if !valid_margins {
            ui.colored_label(ui.visuals().error_fg_color, i18n.t("drawing-settings-margins-error", "Sheet margins must be non-negative."));
        }
        if !valid_text {
            ui.colored_label(ui.visuals().error_fg_color, i18n.t("drawing-settings-text-error", "Font name and text parameters must be valid."));
        }
        if !valid_chain_gap {
            ui.colored_label(ui.visuals().error_fg_color, i18n.t("drawing-settings-chain-gap-error", "Chain gap must be non-negative."));
        }
        if !valid_layers {
            ui.colored_label(
                ui.visuals().error_fg_color,
                i18n.t("drawing-settings-layers-error", "Layers must have valid colors, line types, positive widths and valid element assignments."),
            );
        }
        match &state.result {
            Some(Ok(path)) => {
                ui.weak(path.display().to_string());
            }
            Some(Err(error)) => {
                ui.colored_label(ui.visuals().error_fg_color, error);
            }
            None => {}
        }
        ui.separator();

        let mut accept_parent = false;
        let counts: BTreeMap<&'static str, usize> = [
            ("Standard", state.section_overrides_count(DrawingSettingsSection::Standard)),
            ("SheetFrame", state.section_overrides_count(DrawingSettingsSection::SheetFrame)),
            ("TitleBlock", state.section_overrides_count(DrawingSettingsSection::TitleBlock)),
            ("Layers", state.section_overrides_count(DrawingSettingsSection::Layers)),
            ("Fonts", state.section_overrides_count(DrawingSettingsSection::Fonts)),
            ("Dimensions", state.section_overrides_count(DrawingSettingsSection::Dimensions)),
            ("TechReq", state.section_overrides_count(DrawingSettingsSection::TechReq)),
            ("Tables", state.section_overrides_count(DrawingSettingsSection::Tables)),
        ]
        .into_iter()
        .collect();

        egui::Panel::left("drawing-settings-tree").resizable(true).default_size(195.0).min_size(150.0).show(ui, |ui| {
            egui::ScrollArea::vertical().id_salt("drawing-settings-tree-scroll").show(ui, |ui| {
                state.show_tree_item(ui, DrawingSettingsSection::Standard, counts["Standard"], i18n);
                let header = i18n.t("drawing-settings-tree-appearance", "Appearance");
                egui::CollapsingHeader::new(header).default_open(true).show(ui, |ui| {
                    for &sec in APPEARANCE_SECTIONS {
                        let count = counts[section_key(sec)];
                        if state.only_overridden && count == 0 && state.section != sec {
                            continue;
                        }
                        state.show_tree_item(ui, sec, count, i18n);
                    }
                });
            });
        });

        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::vertical().id_salt("drawing-settings-content").auto_shrink([false, false]).show(ui, |ui| match state.section {
                DrawingSettingsSection::Standard => {
                    accept_parent = state.show_standard_section(ui, i18n);
                }
                DrawingSettingsSection::SheetFrame => state.show_sheet_frame_section(ui, i18n),
                DrawingSettingsSection::TitleBlock => state.show_title_block_section(ui, i18n),
                DrawingSettingsSection::Layers => state.show_layers_section(ui, i18n),
                DrawingSettingsSection::Fonts => state.show_fonts_section(ui, i18n),
                DrawingSettingsSection::Dimensions => state.show_dimensions_section(ui, i18n),
                DrawingSettingsSection::TechReq => state.show_tech_req_section(ui, i18n),
                DrawingSettingsSection::Tables => state.show_tables_section(ui, i18n),
            });
        });

        let mut saved = false;
        if save_clicked || accept_parent {
            let entry = &state.library.entries[state.selected];
            let name = state.name.trim();
            let overwrite = name == entry.name() && entry.source != Source::BuiltIn;
            let standard = if let Some(update) = state.parent_update.as_ref().filter(|_| accept_parent) {
                Ok(update.element.clone())
            } else {
                let mut edited = state.draft.clone();
                edited.name = name.to_owned();
                edited_standard(&entry.element, edited)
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
        saved
    }

    fn show_tree_item(&mut self, ui: &mut egui::Ui, sec: DrawingSettingsSection, count: usize, i18n: &I18n) {
        let text = if count > 0 { format!("{} ({count})", sec.label(i18n)) } else { sec.label(i18n) };
        ui.selectable_value(&mut self.section, sec, text);
    }

    fn refresh_provenance(&mut self) {
        let Some(entry) = self.library.entries.get(self.selected) else { return };
        let as_child = self.name.trim() != entry.name();
        if self.provenance.is_none() || self.provenance_as_child != as_child {
            self.provenance_as_child = as_child;
            self.provenance = StandardProvenance::new(&entry.element, as_child, &self.library).ok();
        }
    }

    fn field_origin(&self, path: &[&str], value: &serde_json::Value) -> Option<ValueOrigin> {
        self.provenance.as_ref().map(|prov| prov.origin(path, value))
    }

    fn section_overrides_count(&self, section: DrawingSettingsSection) -> usize {
        let Some(prov) = &self.provenance else { return 0 };
        if prov.base_template().is_none() {
            return 0;
        }
        let d = &self.draft;
        match section {
            DrawingSettingsSection::Standard => usize::from(prov.is_overridden(&["description"], &json!(d.description))),
            DrawingSettingsSection::SheetFrame => [
                prov.is_overridden(&["default_format"], &json!(d.default_format)),
                prov.is_overridden(&["default_title_block"], &json!(d.default_title_block)),
                prov.is_overridden(&["margins_mm", "left"], &json!(d.margins_mm.left)),
                prov.is_overridden(&["margins_mm", "top"], &json!(d.margins_mm.top)),
                prov.is_overridden(&["margins_mm", "right"], &json!(d.margins_mm.right)),
                prov.is_overridden(&["margins_mm", "bottom"], &json!(d.margins_mm.bottom)),
                prov.is_overridden(&["chain_gap_mm"], &json!(d.chain_gap_mm)),
            ]
            .into_iter()
            .filter(|v| *v)
            .count(),
            DrawingSettingsSection::TitleBlock => {
                d.title_blocks.iter().filter(|(k, v)| prov.table_origin("title_blocks", k, v) == ValueOrigin::Overridden).count()
            }
            DrawingSettingsSection::Layers => {
                let stroke_count = [
                    prov.is_overridden(&["strokes_mm", "thick"], &json!(d.strokes_mm.thick)),
                    prov.is_overridden(&["strokes_mm", "thin"], &json!(d.strokes_mm.thin)),
                ]
                .into_iter()
                .filter(|v| *v)
                .count();
                let base_layers = prov.base_template().map(|b| &b.layers);
                let layer_count: usize = d
                    .layers
                    .iter()
                    .map(|(name, style)| {
                        if base_layers.is_some_and(|m| m.contains_key(name)) {
                            [
                                prov.is_overridden(&["layers", name, "color"], &json!(style.color)),
                                prov.is_overridden(&["layers", name, "line_type"], &json!(style.line_type)),
                                prov.is_overridden(&["layers", name, "width_mm"], &json!(style.width_mm)),
                            ]
                            .into_iter()
                            .filter(|v| *v)
                            .count()
                        } else {
                            1
                        }
                    })
                    .sum();
                let assign_count = LayerAssignments::ALL_ELEMENTS
                    .iter()
                    .filter(|&&el| {
                        let key = LayerAssignments::field_key(el);
                        prov.is_overridden(&["layer_assignments", key], &json!(d.layer_assignments.get(el)))
                    })
                    .count();
                stroke_count + layer_count + assign_count
            }
            DrawingSettingsSection::Fonts => [
                prov.is_overridden(&["text", "font"], &json!(d.text.font)),
                prov.is_overridden(&["text", "slant"], &json!(d.text.slant)),
                prov.is_overridden(&["text", "bold"], &json!(d.text.bold)),
                prov.is_overridden(&["text", "height_mm"], &json!(d.text.height_mm)),
                prov.is_overridden(&["text", "width_factor"], &json!(d.text.width_factor)),
                prov.is_overridden(&["text", "min_width_factor"], &json!(d.text.min_width_factor)),
            ]
            .into_iter()
            .filter(|v| *v)
            .count(),
            DrawingSettingsSection::Dimensions => [
                prov.is_overridden(&["dimensions", "bold"], &json!(d.dimensions.bold)),
                prov.is_overridden(&["dimensions", "arrow_length_mm"], &json!(d.dimensions.arrow_length_mm)),
                prov.is_overridden(&["dimensions", "arrow_width_mm"], &json!(d.dimensions.arrow_width_mm)),
                prov.is_overridden(&["dimensions", "arrow"], &json!(d.dimensions.arrow)),
            ]
            .into_iter()
            .filter(|v| *v)
            .count(),
            DrawingSettingsSection::Tables => {
                let changed = d.tables.iter().filter(|(k, v)| prov.table_origin("tables", k, v) == ValueOrigin::Overridden).count();
                let removed = prov.base_template().map_or(0, |base| base.tables.keys().filter(|k| !d.tables.contains_key(*k)).count());
                changed + removed
            }
            DrawingSettingsSection::TechReq => 0,
        }
    }

    fn show_standard_section(&mut self, ui: &mut egui::Ui, i18n: &I18n) -> bool {
        let mut accept_parent = false;
        let selected_entry = &self.library.entries[self.selected];
        let base_template = self.provenance.as_ref().and_then(StandardProvenance::base_template).cloned();
        let ancestors = self.provenance.as_ref().map(|p| p.ancestors().to_vec()).unwrap_or_default();

        if !ancestors.is_empty() {
            ui.label(format!("{}: {}", i18n.t("drawing-settings-chain", "Inheritance chain"), ancestors.join(" → ")));
        }
        if self.name.trim() != selected_entry.name() {
            ui.weak(format!("{} · {}", i18n.t("drawing-settings-derive-hint", "New derived standard based on"), selected_entry.name()));
        }

        if let Some(update) = &self.parent_update {
            ui.separator();
            ui.label(i18n.t("drawing-settings-parent-available", "Parent standard changes"));
            egui::ScrollArea::vertical().id_salt("parent-change-list").max_height(120.0).show(ui, |ui| {
                for change in &update.changes {
                    ui.label(change);
                }
            });
            let before = &update.before;
            let unchanged = self.name.trim() == before.name && self.draft == *before;
            accept_parent =
                ui.add_enabled(unchanged, egui::Button::new(i18n.t("drawing-settings-parent-update", "Update parent in standard"))).clicked();
            if !unchanged {
                ui.weak(i18n.t("drawing-settings-parent-dirty", "Save your standard edits before updating its parent."));
            }
            ui.separator();
        }

        let desc_origin = self.field_origin(&["description"], &json!(self.draft.description));
        ui.horizontal(|ui| {
            ui.label(i18n.t("drawing-settings-name", "Save under name"));
            ui.add(
                egui::TextEdit::singleline(&mut self.name)
                    .desired_width(220.0)
                    .hint_text(i18n.t("drawing-settings-name-example", "Company standard")),
            );
        });
        if !self.only_overridden || desc_origin == Some(ValueOrigin::Overridden) {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label(i18n.t("drawing-settings-description", "Description"));
                if let Some(origin) = &desc_origin {
                    show_origin_badge(ui, origin, i18n);
                    if *origin == ValueOrigin::Overridden
                        && ui.small_button(i18n.t("drawing-settings-inherit", "Inherit")).clicked()
                        && let Some(base) = &base_template
                    {
                        self.draft.description = base.description.clone();
                    }
                }
            });
            ui.add(egui::TextEdit::multiline(&mut self.draft.description).desired_rows(2).desired_width(360.0));
        }
        accept_parent
    }

    fn show_sheet_frame_section(&mut self, ui: &mut egui::Ui, i18n: &I18n) {
        let base = self.provenance.as_ref().and_then(StandardProvenance::base_template).cloned();
        let format_origin = self.field_origin(&["default_format"], &json!(self.draft.default_format));
        let tb_origin = self.field_origin(&["default_title_block"], &json!(self.draft.default_title_block));
        let m_left_origin = self.field_origin(&["margins_mm", "left"], &json!(self.draft.margins_mm.left));
        let m_top_origin = self.field_origin(&["margins_mm", "top"], &json!(self.draft.margins_mm.top));
        let m_right_origin = self.field_origin(&["margins_mm", "right"], &json!(self.draft.margins_mm.right));
        let m_bottom_origin = self.field_origin(&["margins_mm", "bottom"], &json!(self.draft.margins_mm.bottom));
        let gap_origin = self.field_origin(&["chain_gap_mm"], &json!(self.draft.chain_gap_mm));

        let formats: Vec<String> = self.draft.formats.keys().cloned().collect();
        let title_blocks: Vec<String> = self.draft.title_blocks.keys().cloned().collect();

        let mut shown = false;
        show_param_grid("drawing-sheet-grid", ui, i18n, |ui| {
            if show_param_row(
                ui,
                i18n.t("drawing-settings-default-format", "Default format"),
                format_origin.as_ref(),
                self.only_overridden,
                &mut shown,
                i18n,
                |ui| {
                    egui::ComboBox::from_id_salt("default-format-cb").selected_text(&self.draft.default_format).show_ui(ui, |ui| {
                        for fmt in &formats {
                            ui.selectable_value(&mut self.draft.default_format, fmt.clone(), fmt);
                        }
                    });
                },
            ) && let Some(b) = &base
            {
                self.draft.default_format = b.default_format.clone();
            }
            if show_param_row(
                ui,
                i18n.t("drawing-settings-default-title-block", "Default title block"),
                tb_origin.as_ref(),
                self.only_overridden,
                &mut shown,
                i18n,
                |ui| {
                    egui::ComboBox::from_id_salt("default-tb-cb").selected_text(&self.draft.default_title_block).show_ui(ui, |ui| {
                        for tb in &title_blocks {
                            ui.selectable_value(&mut self.draft.default_title_block, tb.clone(), tb);
                        }
                    });
                },
            ) && let Some(b) = &base
            {
                self.draft.default_title_block = b.default_title_block.clone();
            }
            if show_param_row(
                ui,
                i18n.t("drawing-settings-margin-left", "Left margin, mm"),
                m_left_origin.as_ref(),
                self.only_overridden,
                &mut shown,
                i18n,
                |ui| {
                    ui.add(crate::number::drag(&mut self.draft.margins_mm.left).speed(0.5).range(0.0..=100.0));
                },
            ) && let Some(b) = &base
            {
                self.draft.margins_mm.left = b.margins_mm.left;
            }
            if show_param_row(
                ui,
                i18n.t("drawing-settings-margin-top", "Top margin, mm"),
                m_top_origin.as_ref(),
                self.only_overridden,
                &mut shown,
                i18n,
                |ui| {
                    ui.add(crate::number::drag(&mut self.draft.margins_mm.top).speed(0.5).range(0.0..=100.0));
                },
            ) && let Some(b) = &base
            {
                self.draft.margins_mm.top = b.margins_mm.top;
            }
            if show_param_row(
                ui,
                i18n.t("drawing-settings-margin-right", "Right margin, mm"),
                m_right_origin.as_ref(),
                self.only_overridden,
                &mut shown,
                i18n,
                |ui| {
                    ui.add(crate::number::drag(&mut self.draft.margins_mm.right).speed(0.5).range(0.0..=100.0));
                },
            ) && let Some(b) = &base
            {
                self.draft.margins_mm.right = b.margins_mm.right;
            }
            if show_param_row(
                ui,
                i18n.t("drawing-settings-margin-bottom", "Bottom margin, mm"),
                m_bottom_origin.as_ref(),
                self.only_overridden,
                &mut shown,
                i18n,
                |ui| {
                    ui.add(crate::number::drag(&mut self.draft.margins_mm.bottom).speed(0.5).range(0.0..=100.0));
                },
            ) && let Some(b) = &base
            {
                self.draft.margins_mm.bottom = b.margins_mm.bottom;
            }
            if show_param_row(
                ui,
                i18n.t("drawing-settings-chain-gap", "Sheet chain gap, mm"),
                gap_origin.as_ref(),
                self.only_overridden,
                &mut shown,
                i18n,
                |ui| {
                    ui.add(crate::number::drag(&mut self.draft.chain_gap_mm).speed(0.5).range(0.0..=200.0));
                },
            ) && let Some(b) = &base
            {
                self.draft.chain_gap_mm = b.chain_gap_mm;
            }
        });
        if !shown {
            ui.weak(i18n.t("drawing-settings-no-overrides", "No overridden fields in this section."));
        }
        ui.separator();
        draw_sheet_preview(ui, &self.draft, i18n);
    }

    fn show_title_block_section(&mut self, ui: &mut egui::Ui, i18n: &I18n) {
        if !self.draft.title_blocks.contains_key(&self.selected_title_block) {
            self.selected_title_block = self.draft.title_blocks.keys().next().cloned().unwrap_or_default();
        }
        let keys: Vec<String> = self.draft.title_blocks.keys().cloned().collect();
        let origin = self
            .draft
            .title_blocks
            .get(&self.selected_title_block)
            .and_then(|tbl| self.provenance.as_ref().map(|p| p.table_origin("title_blocks", &self.selected_title_block, tbl)));
        let base_table = self
            .provenance
            .as_ref()
            .and_then(StandardProvenance::base_template)
            .and_then(|b| b.title_blocks.get(&self.selected_title_block))
            .cloned();

        ui.horizontal_wrapped(|ui| {
            ui.label(i18n.t("drawing-settings-title-block-form", "Form"));
            egui::ComboBox::from_id_salt("title-block-select").selected_text(&self.selected_title_block).show_ui(ui, |ui| {
                for key in &keys {
                    if ui.selectable_value(&mut self.selected_title_block, key.clone(), key).changed() {
                        self.table_designer = TableDesignerState::default();
                    }
                }
            });
            if let Some(origin) = &origin {
                show_origin_badge(ui, origin, i18n);
                if *origin == ValueOrigin::Overridden
                    && let Some(base_tbl) = base_table
                    && ui.small_button(i18n.t("drawing-settings-inherit", "Inherit")).clicked()
                {
                    self.draft.title_blocks.insert(self.selected_title_block.clone(), base_tbl);
                    self.table_designer = TableDesignerState::default();
                }
            }
        });
        ui.separator();
        if let Some(table) = self.draft.title_blocks.get_mut(&self.selected_title_block) {
            show_table_designer(ui, &mut self.table_designer, table, self.draft.strokes_mm, i18n);
        }
    }

    fn show_layers_section(&mut self, ui: &mut egui::Ui, i18n: &I18n) {
        let base = self.provenance.as_ref().and_then(StandardProvenance::base_template).cloned();
        let thick_origin = self.field_origin(&["strokes_mm", "thick"], &json!(self.draft.strokes_mm.thick));
        let thin_origin = self.field_origin(&["strokes_mm", "thin"], &json!(self.draft.strokes_mm.thin));

        let mut shown = false;
        show_param_grid("drawing-lines-grid", ui, i18n, |ui| {
            if show_param_row(
                ui,
                i18n.t("drawing-settings-thick", "Main line, mm"),
                thick_origin.as_ref(),
                self.only_overridden,
                &mut shown,
                i18n,
                |ui| {
                    ui.add(crate::number::drag(&mut self.draft.strokes_mm.thick).speed(0.01).min_decimals(2));
                },
            ) && let Some(b) = &base
            {
                self.draft.strokes_mm.thick = b.strokes_mm.thick;
            }
            if show_param_row(
                ui,
                i18n.t("drawing-settings-thin", "Thin line, mm"),
                thin_origin.as_ref(),
                self.only_overridden,
                &mut shown,
                i18n,
                |ui| {
                    ui.add(crate::number::drag(&mut self.draft.strokes_mm.thin).speed(0.01).min_decimals(2));
                },
            ) && let Some(b) = &base
            {
                self.draft.strokes_mm.thin = b.strokes_mm.thin;
            }
        });

        ui.separator();
        ui.strong(i18n.t("drawing-settings-layers-title", "Named layers"));
        ui.horizontal_wrapped(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.new_layer_name)
                    .desired_width(150.0)
                    .hint_text(i18n.t("drawing-settings-layer-new-hint", "New layer")),
            );
            let trimmed = self.new_layer_name.trim().to_owned();
            let duplicate = !trimmed.is_empty() && self.draft.layers.contains_key(&trimmed);
            if ui.add_enabled(!trimmed.is_empty() && !duplicate, egui::Button::new(i18n.t("drawing-settings-layer-add", "+ Add layer"))).clicked() {
                self.draft.layers.insert(
                    trimmed,
                    LayerStyle { color: "#000000".into(), line_type: "solid".into(), width_mm: self.draft.strokes_mm.thin.max(0.1) },
                );
                self.new_layer_name.clear();
            }
            if duplicate {
                ui.colored_label(ui.visuals().error_fg_color, i18n.t("drawing-settings-layer-duplicate", "A layer with this name already exists."));
            }
        });

        let layer_names: Vec<String> = self.draft.layers.keys().cloned().collect();
        let mut remove_layer: Option<String> = None;
        let mut layers_shown = false;
        egui::Grid::new("drawing-layers-grid").num_columns(6).spacing([10.0, 6.0]).show(ui, |ui| {
            ui.strong(i18n.t("drawing-settings-col-layer", "Layer"));
            ui.strong(i18n.t("drawing-settings-col-color", "Color"));
            ui.strong(i18n.t("drawing-settings-col-line-type", "Line type"));
            ui.strong(i18n.t("drawing-settings-col-width", "Width, mm"));
            ui.strong(i18n.t("drawing-settings-col-source", "Source"));
            ui.label("");
            ui.end_row();

            for name in &layer_names {
                let base_layer = base.as_ref().and_then(|b| b.layers.get(name));
                let is_new = base.is_some() && base_layer.is_none();
                let color_origin = self.provenance.as_ref().map(|p| {
                    let cur = &self.draft.layers[name].color;
                    if is_new { ValueOrigin::Overridden } else { p.origin(&["layers", name, "color"], &json!(cur)) }
                });
                let type_origin = self.provenance.as_ref().map(|p| {
                    let cur = &self.draft.layers[name].line_type;
                    if is_new { ValueOrigin::Overridden } else { p.origin(&["layers", name, "line_type"], &json!(cur)) }
                });
                let width_origin = self.provenance.as_ref().map(|p| {
                    let cur = self.draft.layers[name].width_mm;
                    if is_new { ValueOrigin::Overridden } else { p.origin(&["layers", name, "width_mm"], &json!(cur)) }
                });
                let any_overridden = is_new
                    || color_origin == Some(ValueOrigin::Overridden)
                    || type_origin == Some(ValueOrigin::Overridden)
                    || width_origin == Some(ValueOrigin::Overridden);
                if self.only_overridden && !any_overridden {
                    continue;
                }
                layers_shown = true;
                shown = true;

                let used = self.draft.layer_assignments.uses_layer(name);
                let Some(layer) = self.draft.layers.get_mut(name) else { continue };
                ui.label(name);
                ui.horizontal(|ui| {
                    let mut rgb = parse_hex_color(&layer.color).unwrap_or([0, 0, 0]);
                    if ui.color_edit_button_srgb(&mut rgb).changed() {
                        layer.color = format_hex_color(rgb);
                    }
                    ui.monospace(&layer.color);
                    if !is_new
                        && color_origin == Some(ValueOrigin::Overridden)
                        && let Some(b_layer) = base_layer
                        && ui.small_button("↺").clicked()
                    {
                        layer.color = b_layer.color.clone();
                    }
                });
                ui.horizontal(|ui| {
                    egui::ComboBox::from_id_salt(("layer-line-type", name)).selected_text(line_type_label(&layer.line_type, i18n)).show_ui(
                        ui,
                        |ui| {
                            for &(key, _) in BUILTIN_LINE_TYPES {
                                ui.selectable_value(&mut layer.line_type, key.to_owned(), line_type_label(key, i18n));
                            }
                        },
                    );
                    if !is_new
                        && type_origin == Some(ValueOrigin::Overridden)
                        && let Some(b_layer) = base_layer
                        && ui.small_button("↺").clicked()
                    {
                        layer.line_type = b_layer.line_type.clone();
                    }
                });
                ui.horizontal(|ui| {
                    ui.add(crate::number::drag(&mut layer.width_mm).speed(0.01).min_decimals(2).range(0.01..=20.0));
                    if !is_new
                        && width_origin == Some(ValueOrigin::Overridden)
                        && let Some(b_layer) = base_layer
                        && ui.small_button("↺").clicked()
                    {
                        layer.width_mm = b_layer.width_mm;
                    }
                });

                if is_new {
                    show_origin_badge(ui, &ValueOrigin::Overridden, i18n);
                } else if let (Some(co), Some(to), Some(wo)) = (&color_origin, &type_origin, &width_origin) {
                    if any_overridden {
                        let resp = ui.colored_label(ui.visuals().warn_fg_color, i18n.t("drawing-settings-overridden", "Overridden"));
                        resp.on_hover_text(format!(
                            "{}: {} · {}: {} · {}: {}",
                            i18n.t("drawing-settings-col-color", "Color"),
                            origin_text(co, i18n),
                            i18n.t("drawing-settings-col-line-type", "Line type"),
                            origin_text(to, i18n),
                            i18n.t("drawing-settings-col-width", "Width, mm"),
                            origin_text(wo, i18n)
                        ));
                    } else if co == to && to == wo {
                        show_origin_badge(ui, co, i18n);
                    } else {
                        ui.weak(origin_text(co, i18n)).on_hover_text(format!(
                            "{}: {} · {}: {} · {}: {}",
                            i18n.t("drawing-settings-col-color", "Color"),
                            origin_text(co, i18n),
                            i18n.t("drawing-settings-col-line-type", "Line type"),
                            origin_text(to, i18n),
                            i18n.t("drawing-settings-col-width", "Width, mm"),
                            origin_text(wo, i18n)
                        ));
                    }
                } else {
                    ui.label("");
                }

                if let Some(b_layer) = base_layer {
                    if any_overridden && ui.small_button(i18n.t("drawing-settings-inherit", "Inherit")).clicked() {
                        *layer = b_layer.clone();
                    } else {
                        ui.label("");
                    }
                } else {
                    let can_delete = !used && layer_names.len() > 1;
                    let resp = ui.add_enabled(can_delete, egui::Button::new(i18n.t("drawing-settings-layer-delete", "Delete")).small());
                    if resp.clicked() {
                        remove_layer = Some(name.clone());
                    } else if used {
                        resp.on_disabled_hover_text(i18n.t("drawing-settings-layer-in-use", "Layer is assigned to an element."));
                    }
                }
                ui.end_row();
            }
        });
        if let Some(rm) = remove_layer {
            self.draft.layers.remove(&rm);
        }
        if self.only_overridden && !layers_shown {
            ui.weak(i18n.t("drawing-settings-no-overrides", "No overridden fields in this section."));
        }

        ui.separator();
        ui.strong(i18n.t("drawing-settings-assignments-title", "Element assignments"));
        let updated_names: Vec<String> = self.draft.layers.keys().cloned().collect();
        let mut assign_shown = false;
        show_param_grid("drawing-assignments-grid", ui, i18n, |ui| {
            for &el in LayerAssignments::ALL_ELEMENTS {
                let key = LayerAssignments::field_key(el);
                let origin = self.field_origin(&["layer_assignments", key], &json!(self.draft.layer_assignments.get(el)));
                let current = self.draft.layer_assignments.get_mut(el);
                if show_param_row(ui, element_label(el, i18n), origin.as_ref(), self.only_overridden, &mut assign_shown, i18n, |ui| {
                    egui::ComboBox::from_id_salt(("layer-assign", key)).selected_text(current.as_str()).show_ui(ui, |ui| {
                        for name in &updated_names {
                            ui.selectable_value(current, name.clone(), name);
                        }
                    });
                }) && let Some(b) = &base
                {
                    *current = b.layer_assignments.get(el).to_owned();
                }
            }
        });
        if !shown && !assign_shown && self.only_overridden {
            ui.weak(i18n.t("drawing-settings-no-overrides", "No overridden fields in this section."));
        }
        ui.separator();
        draw_layers_preview(ui, &self.draft.layers, i18n);
    }

    fn show_fonts_section(&mut self, ui: &mut egui::Ui, i18n: &I18n) {
        let base = self.provenance.as_ref().and_then(StandardProvenance::base_template).cloned();
        let font_origin = self.field_origin(&["text", "font"], &json!(self.draft.text.font));
        let slant_origin = self.field_origin(&["text", "slant"], &json!(self.draft.text.slant));
        let bold_origin = self.field_origin(&["text", "bold"], &json!(self.draft.text.bold));
        let height_origin = self.field_origin(&["text", "height_mm"], &json!(self.draft.text.height_mm));
        let wf_origin = self.field_origin(&["text", "width_factor"], &json!(self.draft.text.width_factor));
        let min_wf_origin = self.field_origin(&["text", "min_width_factor"], &json!(self.draft.text.min_width_factor));

        let mut available_fonts = vec![DEFAULT_FONT_FAMILY.to_string()];
        for name in crate::fonts::available_ui_fonts() {
            if !available_fonts.contains(&name) {
                available_fonts.push(name);
            }
        }

        let mut shown = false;
        show_param_grid("drawing-fonts-grid", ui, i18n, |ui| {
            if show_param_row(
                ui,
                i18n.t("drawing-settings-font-family", "Font"),
                font_origin.as_ref(),
                self.only_overridden,
                &mut shown,
                i18n,
                |ui| {
                    ui.horizontal(|ui| {
                        ui.add(egui::TextEdit::singleline(&mut self.draft.text.font).desired_width(170.0));
                        egui::ComboBox::from_id_salt("font-preset-cb")
                            .selected_text(i18n.t("drawing-settings-font-pick", "Pick"))
                            .width(70.0)
                            .show_ui(ui, |ui| {
                                for f in &available_fonts {
                                    ui.selectable_value(&mut self.draft.text.font, f.clone(), f);
                                }
                            });
                    });
                },
            ) && let Some(b) = &base
            {
                self.draft.text.font = b.text.font.clone();
            }
            if show_param_row(
                ui,
                i18n.t("drawing-settings-font-slant", "Slant"),
                slant_origin.as_ref(),
                self.only_overridden,
                &mut shown,
                i18n,
                |ui| {
                    let regular = i18n.t("drawing-settings-slant-regular", "Regular");
                    let slanted = i18n.t("drawing-settings-slant-slanted", "Slanted");
                    let text = match self.draft.text.slant {
                        Slant::Regular => regular,
                        Slant::Slanted => slanted,
                    };
                    egui::ComboBox::from_id_salt("font-slant-cb").selected_text(text).show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.draft.text.slant, Slant::Regular, regular);
                        ui.selectable_value(&mut self.draft.text.slant, Slant::Slanted, slanted);
                    });
                },
            ) && let Some(b) = &base
            {
                self.draft.text.slant = b.text.slant;
            }
            if show_param_row(ui, i18n.t("drawing-settings-font-bold", "Bold"), bold_origin.as_ref(), self.only_overridden, &mut shown, i18n, |ui| {
                ui.checkbox(&mut self.draft.text.bold, "");
            }) && let Some(b) = &base
            {
                self.draft.text.bold = b.text.bold;
            }
            if show_param_row(
                ui,
                i18n.t("drawing-settings-font-height", "Text height, mm"),
                height_origin.as_ref(),
                self.only_overridden,
                &mut shown,
                i18n,
                |ui| {
                    ui.horizontal(|ui| {
                        ui.add(crate::number::drag(&mut self.draft.text.height_mm).speed(0.1).min_decimals(1));
                        for &h in GOST_HEIGHTS_MM.iter().take(4) {
                            if ui.small_button(format!("{h}")).clicked() {
                                self.draft.text.height_mm = h;
                            }
                        }
                    });
                },
            ) && let Some(b) = &base
            {
                self.draft.text.height_mm = b.text.height_mm;
            }
            if show_param_row(
                ui,
                i18n.t("drawing-settings-font-width-factor", "Width factor"),
                wf_origin.as_ref(),
                self.only_overridden,
                &mut shown,
                i18n,
                |ui| {
                    ui.add(crate::number::drag(&mut self.draft.text.width_factor).speed(0.01).min_decimals(2));
                },
            ) && let Some(b) = &base
            {
                self.draft.text.width_factor = b.text.width_factor;
            }
            if show_param_row(
                ui,
                i18n.t("drawing-settings-font-min-width-factor", "Min width factor"),
                min_wf_origin.as_ref(),
                self.only_overridden,
                &mut shown,
                i18n,
                |ui| {
                    ui.add(crate::number::drag(&mut self.draft.text.min_width_factor).speed(0.01).min_decimals(2));
                },
            ) && let Some(b) = &base
            {
                self.draft.text.min_width_factor = b.text.min_width_factor;
            }
        });
        if !shown {
            ui.weak(i18n.t("drawing-settings-no-overrides", "No overridden fields in this section."));
        }
        ui.separator();
        draw_font_preview(ui, &self.draft.text, i18n);
    }

    fn show_dimensions_section(&mut self, ui: &mut egui::Ui, i18n: &I18n) {
        let base = self.provenance.as_ref().and_then(StandardProvenance::base_template).cloned();
        let bold_origin = self.field_origin(&["dimensions", "bold"], &json!(self.draft.dimensions.bold));
        let len_origin = self.field_origin(&["dimensions", "arrow_length_mm"], &json!(self.draft.dimensions.arrow_length_mm));
        let width_origin = self.field_origin(&["dimensions", "arrow_width_mm"], &json!(self.draft.dimensions.arrow_width_mm));
        let arrow_origin = self.field_origin(&["dimensions", "arrow"], &json!(self.draft.dimensions.arrow));

        let mut shown = false;
        show_param_grid("drawing-dimensions-grid", ui, i18n, |ui| {
            if show_param_row(
                ui,
                i18n.t("drawing-settings-dimension-bold", "Bold dimension numbers"),
                bold_origin.as_ref(),
                self.only_overridden,
                &mut shown,
                i18n,
                |ui| {
                    ui.checkbox(&mut self.draft.dimensions.bold, "");
                },
            ) && let Some(b) = &base
            {
                self.draft.dimensions.bold = b.dimensions.bold;
            }
            if show_param_row(
                ui,
                i18n.t("drawing-settings-arrow-length", "Arrow length, mm"),
                len_origin.as_ref(),
                self.only_overridden,
                &mut shown,
                i18n,
                |ui| {
                    ui.add(crate::number::drag(&mut self.draft.dimensions.arrow_length_mm).speed(0.1).min_decimals(1));
                },
            ) && let Some(b) = &base
            {
                self.draft.dimensions.arrow_length_mm = b.dimensions.arrow_length_mm;
            }
            if show_param_row(
                ui,
                i18n.t("drawing-settings-arrow-width", "Arrow width, mm"),
                width_origin.as_ref(),
                self.only_overridden,
                &mut shown,
                i18n,
                |ui| {
                    ui.add(crate::number::drag(&mut self.draft.dimensions.arrow_width_mm).speed(0.1).min_decimals(1));
                },
            ) && let Some(b) = &base
            {
                self.draft.dimensions.arrow_width_mm = b.dimensions.arrow_width_mm;
            }
            if show_param_row(
                ui,
                i18n.t("drawing-settings-arrow", "Arrow shape"),
                arrow_origin.as_ref(),
                self.only_overridden,
                &mut shown,
                i18n,
                |ui| {
                    let filled = i18n.t("drawing-settings-arrow-filled", "Filled triangle");
                    let outline = i18n.t("drawing-settings-arrow-outline", "Outline triangle");
                    let selected = match self.draft.dimensions.arrow {
                        DimensionArrow::FilledTriangle => filled,
                        DimensionArrow::OutlineTriangle => outline,
                    };
                    egui::ComboBox::from_id_salt("dimension-arrow").selected_text(selected).show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.draft.dimensions.arrow, DimensionArrow::FilledTriangle, filled);
                        ui.selectable_value(&mut self.draft.dimensions.arrow, DimensionArrow::OutlineTriangle, outline);
                    });
                },
            ) && let Some(b) = &base
            {
                self.draft.dimensions.arrow = b.dimensions.arrow;
            }
        });
        if !shown {
            ui.weak(i18n.t("drawing-settings-no-overrides", "No overridden fields in this section."));
        }
        ui.separator();
        draw_dimension_preview(ui, self.draft.dimensions, self.draft.strokes_mm, i18n);
    }

    fn show_tech_req_section(&mut self, ui: &mut egui::Ui, i18n: &I18n) {
        ui.horizontal_wrapped(|ui| {
            show_save_scope(ui, &mut self.save_scope, self.project.is_some(), i18n);
        });
        ui.horizontal_wrapped(|ui| {
            ui.label(i18n.t("drawing-settings-tr-templates", "TR templates"));
            let tpl_entries = &self.tech_req_templates.entries;
            self.selected_tr_template = self.selected_tr_template.min(tpl_entries.len().saturating_sub(1));
            let tpl_name = tpl_entries.get(self.selected_tr_template).map_or("", library::Entry::name);
            egui::ComboBox::from_id_salt("tr-template-select").selected_text(tpl_name).show_ui(ui, |ui| {
                for (idx, item) in tpl_entries.iter().enumerate() {
                    ui.selectable_value(&mut self.selected_tr_template, idx, item.name());
                }
            });
            if let Some(tpl_entry) = tpl_entries.get(self.selected_tr_template)
                && let Ok(tpl_block) = serde_json::from_value::<TextBlock>(tpl_entry.element["block"].clone())
            {
                if ui.button(i18n.t("drawing-settings-tr-load", "Load")).clicked() {
                    self.sample_text_block = tpl_block.clone();
                    self.text_block_editor = TextBlockEditorState::default();
                }
                if ui.button(i18n.t("drawing-settings-tr-append", "Append")).clicked() {
                    self.sample_text_block.paragraphs.extend(tpl_block.paragraphs);
                }
            }
            ui.add(
                egui::TextEdit::singleline(&mut self.save_tr_template_name)
                    .desired_width(130.0)
                    .hint_text(i18n.t("drawing-settings-tr-template-hint", "Template name")),
            );
            let tpl_save_name = self.save_tr_template_name.trim().to_string();
            if ui.add_enabled(!tpl_save_name.is_empty(), egui::Button::new(i18n.t("drawing-settings-tr-save-template", "Save template"))).clicked() {
                let target_project = (self.save_scope == SaveScope::Project).then_some(self.project.as_deref()).flatten();
                let overwrite = self.tech_req_templates.get(&tpl_save_name);
                let element = json!({ "name": tpl_save_name, "block": self.sample_text_block });
                let res = library::save_element("tech_req_template", &element, overwrite, target_project);
                if res.is_ok() {
                    self.tech_req_templates = library::load("tech_req_template", self.project.as_deref());
                }
                self.result = Some(res);
            }
        });

        ui.horizontal_wrapped(|ui| {
            ui.label(i18n.t("drawing-settings-tr-items", "Standard items"));
            let item_entries = &self.tech_req_items.entries;
            self.selected_tr_item = self.selected_tr_item.min(item_entries.len().saturating_sub(1));
            let item_name = item_entries.get(self.selected_tr_item).map_or("", library::Entry::name);
            egui::ComboBox::from_id_salt("tr-item-select").selected_text(item_name).show_ui(ui, |ui| {
                for (idx, item) in item_entries.iter().enumerate() {
                    ui.selectable_value(&mut self.selected_tr_item, idx, item.name());
                }
            });
            if let Some(item_entry) = item_entries.get(self.selected_tr_item)
                && let Ok(para) = serde_json::from_value::<TextParagraph>(item_entry.element["paragraph"].clone())
            {
                if ui.button(i18n.t("drawing-settings-tr-insert-first", "As item 1")).clicked() {
                    self.sample_text_block.paragraphs.insert(0, para.clone());
                    self.text_block_editor.selected = 0;
                }
                if ui.button(i18n.t("drawing-settings-tr-insert-before", "Before current")).clicked() {
                    let idx = self.text_block_editor.selected.min(self.sample_text_block.paragraphs.len());
                    self.sample_text_block.paragraphs.insert(idx, para.clone());
                    self.text_block_editor.selected = idx;
                }
                if ui.button(i18n.t("drawing-settings-tr-insert-after", "After current")).clicked() {
                    let idx = (self.text_block_editor.selected + 1).min(self.sample_text_block.paragraphs.len());
                    self.sample_text_block.paragraphs.insert(idx, para);
                    self.text_block_editor.selected = idx;
                }
            }
            ui.add(
                egui::TextEdit::singleline(&mut self.save_tr_item_name)
                    .desired_width(130.0)
                    .hint_text(i18n.t("drawing-settings-tr-item-hint", "Item name")),
            );
            let item_save_name = self.save_tr_item_name.trim().to_string();
            if ui.add_enabled(!item_save_name.is_empty(), egui::Button::new(i18n.t("drawing-settings-tr-save-item", "Save item"))).clicked() {
                let idx = self.text_block_editor.selected.min(self.sample_text_block.paragraphs.len().saturating_sub(1));
                if let Some(para) = self.sample_text_block.paragraphs.get(idx) {
                    let target_project = (self.save_scope == SaveScope::Project).then_some(self.project.as_deref()).flatten();
                    let overwrite = self.tech_req_items.get(&item_save_name);
                    let element = json!({ "name": item_save_name, "paragraph": para });
                    let res = library::save_element("tech_req_item", &element, overwrite, target_project);
                    if res.is_ok() {
                        self.tech_req_items = library::load("tech_req_item", self.project.as_deref());
                    }
                    self.result = Some(res);
                }
            }
        });

        ui.separator();
        show_text_block_editor(ui, &mut self.text_block_editor, &mut self.sample_text_block, i18n);
    }

    fn show_tables_section(&mut self, ui: &mut egui::Ui, i18n: &I18n) {
        ui.horizontal_wrapped(|ui| {
            ui.label(i18n.t("drawing-settings-table-select", "Table"));
            let selected_label =
                if matches!(&self.table_target, TableTarget::Library(n) if n.is_empty()) { "—".to_owned() } else { self.table_target.label(i18n) };
            egui::ComboBox::from_id_salt("drawing-table-select").selected_text(selected_label).show_ui(ui, |ui| {
                for name in self.draft.tables.keys() {
                    let target = TableTarget::Standard(name.clone());
                    if ui.selectable_label(self.table_target == target, target.label(i18n)).clicked() {
                        self.save_table_name = name.clone();
                        self.table_target = target;
                        self.custom_table = None;
                        self.table_designer = TableDesignerState::default();
                    }
                }
                for entry in &self.table_library.entries {
                    let target = TableTarget::Library(entry.name().to_owned());
                    if ui.selectable_label(self.table_target == target, target.label(i18n)).clicked()
                        && let Ok(tpl) = serde_json::from_value::<TableTemplate>(entry.element["table"].clone())
                    {
                        self.table_target = target;
                        self.custom_table = Some(tpl);
                        self.save_table_name = entry.name().to_owned();
                        self.table_designer = TableDesignerState::default();
                    }
                }
            });
            ui.add(
                egui::TextEdit::singleline(&mut self.new_table_name)
                    .desired_width(120.0)
                    .hint_text(i18n.t("drawing-settings-table-new-hint", "New table")),
            );
            let new_name = self.new_table_name.trim().to_string();
            if ui.add_enabled(!new_name.is_empty(), egui::Button::new(i18n.t("drawing-settings-table-add", "+ Create table"))).clicked() {
                let tpl = TableTemplate {
                    columns_mm: vec![30.0, 50.0, 30.0],
                    rows_mm: vec![8.0, 8.0, 8.0],
                    header_rows: 1,
                    thin_h: Vec::new(),
                    thin_v: Vec::new(),
                    cells: Vec::new(),
                };
                self.table_target = TableTarget::Library(new_name.clone());
                self.custom_table = Some(tpl);
                self.save_table_name = new_name;
                self.new_table_name.clear();
                self.table_designer = TableDesignerState::default();
            }
        });

        ui.horizontal_wrapped(|ui| {
            show_save_scope(ui, &mut self.save_scope, self.project.is_some(), i18n);
            ui.label(i18n.t("drawing-settings-table-save-name", "Table name"));
            ui.add(egui::TextEdit::singleline(&mut self.save_table_name).desired_width(140.0));
            let save_name = self.save_table_name.trim().to_string();
            let active_tpl = match &self.table_target {
                TableTarget::Standard(name) => self.draft.tables.get(name),
                TableTarget::Library(_) => self.custom_table.as_ref(),
            };
            let can_save = !save_name.is_empty() && active_tpl.is_some();
            if ui
                .add_enabled(
                    can_save && !self.draft.tables.contains_key(&save_name),
                    egui::Button::new(i18n.t("drawing-settings-table-include", "Add to standard")),
                )
                .clicked()
                && let Some(tpl) = active_tpl.cloned()
            {
                self.draft.tables.insert(save_name.clone(), tpl);
                self.table_target = TableTarget::Standard(save_name);
                self.custom_table = None;
                self.result = None;
            } else if ui.add_enabled(can_save, egui::Button::new(i18n.t("drawing-settings-table-save", "Save to library"))).clicked()
                && let Some(tpl) = active_tpl.cloned()
            {
                let target_project = (self.save_scope == SaveScope::Project).then_some(self.project.as_deref()).flatten();
                let overwrite = self.table_library.get(&save_name);
                let element = json!({ "name": save_name, "table": tpl });
                let res = library::save_element("table", &element, overwrite, target_project);
                if res.is_ok() {
                    self.table_library = library::load("table", self.project.as_deref());
                    self.table_target = TableTarget::Library(save_name);
                    self.custom_table = Some(tpl);
                }
                self.result = Some(res);
            }
        });

        if let TableTarget::Standard(name) = &self.table_target.clone()
            && let Some(tbl) = self.draft.tables.get(name)
        {
            let origin = self.provenance.as_ref().map(|p| p.table_origin("tables", name, tbl));
            let base_table = self.provenance.as_ref().and_then(StandardProvenance::base_template).and_then(|b| b.tables.get(name)).cloned();
            ui.horizontal_wrapped(|ui| {
                ui.weak(i18n.t("drawing-settings-table-included", "Save the standard to keep this table with it."));
                if let Some(origin) = &origin {
                    show_origin_badge(ui, origin, i18n);
                    if *origin == ValueOrigin::Overridden {
                        if let Some(base_tbl) = base_table {
                            if ui.small_button(i18n.t("drawing-settings-inherit", "Inherit")).clicked() {
                                self.draft.tables.insert(name.clone(), base_tbl);
                                self.table_designer = TableDesignerState::default();
                            }
                        } else if ui.small_button(i18n.t("drawing-settings-table-remove", "Remove from standard")).clicked() {
                            self.draft.tables.remove(name);
                            self.reset_table_selection();
                        }
                    }
                }
            });
        }

        ui.separator();
        let table = match &self.table_target {
            TableTarget::Standard(name) => self.draft.tables.get_mut(name),
            TableTarget::Library(_) => self.custom_table.as_mut(),
        };
        if let Some(table) = table {
            show_table_designer(ui, &mut self.table_designer, table, self.draft.strokes_mm, i18n);
        }
    }

    fn reset_table_selection(&mut self) {
        if let Some(first) = self.draft.tables.keys().next().cloned() {
            self.table_target = TableTarget::Standard(first.clone());
            self.custom_table = None;
            self.save_table_name = first;
        } else if let Some(entry) = self.table_library.entries.first()
            && let Ok(tpl) = serde_json::from_value::<TableTemplate>(entry.element["table"].clone())
        {
            self.table_target = TableTarget::Library(entry.name().to_owned());
            self.custom_table = Some(tpl);
            self.save_table_name = entry.name().to_owned();
        } else {
            self.table_target = TableTarget::Library(String::new());
            self.custom_table = None;
            self.save_table_name.clear();
        }
        self.table_designer = TableDesignerState::default();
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
            self.draft = template;
            self.provenance_as_child = self.name.trim() != entry.name();
            self.provenance = StandardProvenance::new(&entry.element, self.provenance_as_child, &self.library).ok();
            self.selected_title_block = if self.draft.title_blocks.contains_key(&self.draft.default_title_block) {
                self.draft.default_title_block.clone()
            } else {
                self.draft.title_blocks.keys().next().cloned().unwrap_or_default()
            };
            if preserve_library_draft && self.custom_table.is_some() {
                return;
            }
            self.reset_table_selection();
        }
    }
}

fn section_key(sec: DrawingSettingsSection) -> &'static str {
    match sec {
        DrawingSettingsSection::Standard => "Standard",
        DrawingSettingsSection::SheetFrame => "SheetFrame",
        DrawingSettingsSection::TitleBlock => "TitleBlock",
        DrawingSettingsSection::Layers => "Layers",
        DrawingSettingsSection::Fonts => "Fonts",
        DrawingSettingsSection::Dimensions => "Dimensions",
        DrawingSettingsSection::TechReq => "TechReq",
        DrawingSettingsSection::Tables => "Tables",
    }
}

fn show_param_grid(id: &str, ui: &mut egui::Ui, i18n: &I18n, body: impl FnOnce(&mut egui::Ui)) {
    egui::Grid::new(id).num_columns(4).spacing([12.0, 6.0]).show(ui, |ui| {
        ui.strong(i18n.t("drawing-settings-col-param", "Parameter"));
        ui.strong(i18n.t("drawing-settings-col-value", "Value"));
        ui.strong(i18n.t("drawing-settings-col-source", "Source"));
        ui.label("");
        ui.end_row();
        body(ui);
    });
}

fn show_param_row(
    ui: &mut egui::Ui,
    label: &str,
    origin: Option<&ValueOrigin>,
    only_overridden: bool,
    shown_any: &mut bool,
    i18n: &I18n,
    editor: impl FnOnce(&mut egui::Ui),
) -> bool {
    if only_overridden && origin != Some(&ValueOrigin::Overridden) {
        return false;
    }
    *shown_any = true;
    ui.label(label);
    editor(ui);
    let mut inherit = false;
    if let Some(origin) = origin {
        show_origin_badge(ui, origin, i18n);
        if *origin == ValueOrigin::Overridden && ui.small_button(i18n.t("drawing-settings-inherit", "Inherit")).clicked() {
            inherit = true;
        } else {
            ui.label("");
        }
    } else {
        ui.label("");
        ui.label("");
    }
    ui.end_row();
    inherit
}

fn show_origin_badge(ui: &mut egui::Ui, origin: &ValueOrigin, i18n: &I18n) {
    match origin {
        ValueOrigin::Root(name) | ValueOrigin::Inherited(name) => {
            ui.weak(name);
        }
        ValueOrigin::Overridden => {
            ui.colored_label(ui.visuals().warn_fg_color, i18n.t("drawing-settings-overridden", "Overridden"));
        }
    }
}

fn draw_sheet_preview(ui: &mut egui::Ui, draft: &StandardTemplate, i18n: &I18n) {
    ui.label(i18n.t("drawing-settings-preview", "Preview"));
    let Some(fmt) = draft.formats.get(&draft.default_format) else { return };
    let (w_mm, h_mm) = match fmt.default_orientation {
        Orientation::Portrait => (fmt.short_mm, fmt.long_mm),
        Orientation::Landscape => (fmt.long_mm, fmt.short_mm),
    };
    if w_mm <= 0.0 || h_mm <= 0.0 {
        return;
    }
    let avail = egui::vec2(320.0, 170.0);
    let (rect, _) = ui.allocate_exact_size(avail, egui::Sense::hover());
    let painter = ui.painter_at(rect);
    let scale = ((avail.x - 16.0) / w_mm as f32).min((avail.y - 16.0) / h_mm as f32).max(0.1);
    let sheet_size = egui::vec2(w_mm as f32 * scale, h_mm as f32 * scale);
    let sheet_rect = egui::Rect::from_center_size(rect.center(), sheet_size);

    let line_color = ui.visuals().text_color();
    let weak_color = ui.visuals().weak_text_color();
    painter.rect_stroke(sheet_rect, 0.0, egui::Stroke::new(1.0, weak_color), egui::StrokeKind::Inside);

    let m = draft.margins_mm;
    let frame_rect = egui::Rect::from_min_max(
        egui::pos2(sheet_rect.min.x + m.left as f32 * scale, sheet_rect.min.y + m.top as f32 * scale),
        egui::pos2(sheet_rect.max.x - m.right as f32 * scale, sheet_rect.max.y - m.bottom as f32 * scale),
    );
    if frame_rect.width() > 2.0 && frame_rect.height() > 2.0 {
        painter.rect_stroke(frame_rect, 0.0, egui::Stroke::new(1.6, line_color), egui::StrokeKind::Inside);
        if let Some(tb) = draft.title_blocks.get(&draft.default_title_block) {
            let tb_w = (tb.total_width_mm() as f32 * scale).min(frame_rect.width());
            let tb_h = (tb.total_height_mm() as f32 * scale).min(frame_rect.height());
            let tb_rect = egui::Rect::from_min_max(egui::pos2(frame_rect.max.x - tb_w, frame_rect.max.y - tb_h), frame_rect.max);
            painter.rect_stroke(tb_rect, 0.0, egui::Stroke::new(1.2, line_color), egui::StrokeKind::Inside);
        }
    }
    ui.weak(format!(
        "{} ({w_mm:.0}×{h_mm:.0} мм), отступы: Л {:.1}, В {:.1}, П {:.1}, Н {:.1} мм",
        draft.default_format, m.left, m.top, m.right, m.bottom
    ));
}

fn draw_layers_preview(ui: &mut egui::Ui, layers: &BTreeMap<String, LayerStyle>, i18n: &I18n) {
    ui.label(i18n.t("drawing-settings-preview", "Preview"));
    if layers.is_empty() {
        return;
    }
    let row_h = 22.0_f32;
    let total_h = (layers.len() as f32 * row_h + 8.0).max(28.0);
    let (rect, _) = ui.allocate_exact_size(egui::vec2(380.0, total_h), egui::Sense::hover());
    let painter = ui.painter_at(rect);
    let text_color = ui.visuals().text_color();
    let font = egui::FontId::proportional(12.0);
    let px_per_mm = 4.0_f32;

    for (idx, (name, layer)) in layers.iter().enumerate() {
        let y = rect.min.y + 14.0 + idx as f32 * row_h;
        painter.text(egui::pos2(rect.min.x + 4.0, y), egui::Align2::LEFT_CENTER, name, font.clone(), text_color);

        let x_start = rect.min.x + 115.0;
        let x_end = rect.min.x + 295.0;
        let color = parse_hex_color(&layer.color).map_or(text_color, |[r, g, b]| egui::Color32::from_rgb(r, g, b));
        let stroke = egui::Stroke::new((layer.width_mm as f32 * px_per_mm).max(0.8), color);
        let dash = line_type_dash_mm(&layer.line_type).unwrap_or(&[]);
        if dash.is_empty() {
            painter.line_segment([egui::pos2(x_start, y), egui::pos2(x_end, y)], stroke);
        } else {
            let mut x = x_start;
            let mut i = 0;
            while x < x_end {
                let seg = (dash[i % dash.len()] as f32 * px_per_mm).max(1.0);
                let next = (x + seg).min(x_end);
                if i % 2 == 0 {
                    painter.line_segment([egui::pos2(x, y), egui::pos2(next, y)], stroke);
                }
                x = next;
                i += 1;
            }
        }
        painter.text(egui::pos2(x_end + 10.0, y), egui::Align2::LEFT_CENTER, format!("{:.2} мм", layer.width_mm), font.clone(), text_color);
    }
}

fn origin_text<'a>(origin: &'a ValueOrigin, i18n: &'a I18n) -> &'a str {
    match origin {
        ValueOrigin::Root(name) | ValueOrigin::Inherited(name) => name.as_str(),
        ValueOrigin::Overridden => i18n.t("drawing-settings-overridden", "Overridden"),
    }
}

fn line_type_label<'a>(key: &'a str, i18n: &'a I18n) -> &'a str {
    match key {
        "solid" => i18n.t("drawing-settings-line-solid", "Solid"),
        "dashed" => i18n.t("drawing-settings-line-dashed", "Dashed"),
        "dash_dot" => i18n.t("drawing-settings-line-dash-dot", "Dash-dot"),
        "dash_double_dot" => i18n.t("drawing-settings-line-dash-double-dot", "Dash-double-dot"),
        _ => key,
    }
}

fn element_label(el: DrawingElement, i18n: &I18n) -> &str {
    match el {
        DrawingElement::Contour => i18n.t("drawing-settings-el-contour", "Visible contour"),
        DrawingElement::Hidden => i18n.t("drawing-settings-el-hidden", "Hidden lines"),
        DrawingElement::Centerline => i18n.t("drawing-settings-el-centerline", "Centerlines"),
        DrawingElement::BendUp => i18n.t("drawing-settings-el-bend-up", "Bend up"),
        DrawingElement::BendDown => i18n.t("drawing-settings-el-bend-down", "Bend down"),
        DrawingElement::DimensionLine => i18n.t("drawing-settings-el-dim-line", "Dimension lines"),
        DrawingElement::ExtensionLine => i18n.t("drawing-settings-el-ext-line", "Extension lines"),
        DrawingElement::DimensionArrow => i18n.t("drawing-settings-el-dim-arrow", "Dimension arrows"),
        DrawingElement::DimensionText => i18n.t("drawing-settings-el-dim-text", "Dimension text"),
        DrawingElement::Frame => i18n.t("drawing-settings-el-frame", "Frame and title block"),
        DrawingElement::Thin => i18n.t("drawing-settings-el-thin", "Thin lines"),
        DrawingElement::Text => i18n.t("drawing-settings-el-text", "Text and notes"),
    }
}

fn valid_layers(draft: &StandardTemplate) -> bool {
    !draft.layers.is_empty()
        && draft.layers.iter().all(|(name, style)| !name.trim().is_empty() && name.trim() == name && style.is_valid())
        && LayerAssignments::ALL_ELEMENTS.iter().all(|&el| draft.layers.contains_key(draft.layer_assignments.get(el)))
}

fn draw_font_preview(ui: &mut egui::Ui, text: &DefaultText, i18n: &I18n) {
    ui.label(i18n.t("drawing-settings-preview", "Preview"));
    let (rect, _) = ui.allocate_exact_size(egui::vec2(340.0, 64.0), egui::Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect_stroke(rect, 2.0, egui::Stroke::new(1.0, ui.visuals().weak_text_color()), egui::StrokeKind::Inside);
    let px_size = (text.height_mm as f32 * 4.5).clamp(10.0, 36.0);
    let family = if crate::fonts::ready(ui.ctx()) { crate::fonts::egui_family(text.slant) } else { egui::FontFamily::Proportional };
    let font_id = egui::FontId::new(px_size, family);
    painter.text(rect.center(), egui::Align2::CENTER_CENTER, "АБВГД 12345 ⌀20±0,1", font_id, ui.visuals().text_color());
    ui.weak(format!("{} · h = {:.1} мм · k = {:.2} (min {:.2})", text.font, text.height_mm, text.width_factor, text.min_width_factor));
}

fn draw_dimension_preview(ui: &mut egui::Ui, dims: DimensionStyle, strokes: Strokes, i18n: &I18n) {
    ui.label(i18n.t("drawing-settings-preview", "Preview"));
    let (rect, _) = ui.allocate_exact_size(egui::vec2(340.0, 86.0), egui::Sense::hover());
    let painter = ui.painter_at(rect);
    let color = ui.visuals().text_color();
    let px_per_mm = 4.0_f32;
    let thin = egui::Stroke::new((strokes.thin as f32 * px_per_mm).max(0.8), color);

    let x_left = rect.min.x + 56.0;
    let x_right = rect.max.x - 56.0;
    let y_dim = rect.min.y + 52.0;
    painter.line_segment([egui::pos2(x_left, rect.max.y - 10.0), egui::pos2(x_left, y_dim - 14.0)], thin);
    painter.line_segment([egui::pos2(x_right, rect.max.y - 10.0), egui::pos2(x_right, y_dim - 14.0)], thin);

    let arrow_len = (dims.arrow_length_mm as f32 * px_per_mm).clamp(4.0, 40.0);
    let half_w = (dims.arrow_width_mm as f32 * px_per_mm * 0.5).clamp(1.5, 18.0);
    let line_start = if dims.arrow == DimensionArrow::OutlineTriangle { x_left + arrow_len } else { x_left };
    let line_end = if dims.arrow == DimensionArrow::OutlineTriangle { x_right - arrow_len } else { x_right };
    painter.line_segment([egui::pos2(line_start, y_dim), egui::pos2(line_end, y_dim)], thin);

    for (tip_x, dir) in [(x_left, 1.0_f32), (x_right, -1.0_f32)] {
        let base_x = tip_x + dir * arrow_len;
        let pts = vec![egui::pos2(tip_x, y_dim), egui::pos2(base_x, y_dim - half_w), egui::pos2(base_x, y_dim + half_w)];
        match dims.arrow {
            DimensionArrow::FilledTriangle => {
                painter.add(egui::Shape::convex_polygon(pts, color, egui::Stroke::NONE));
            }
            DimensionArrow::OutlineTriangle => {
                painter.add(egui::Shape::closed_line(pts, thin));
            }
        }
    }

    let family = if crate::fonts::ready(ui.ctx()) { crate::fonts::egui_family(Slant::Slanted) } else { egui::FontFamily::Proportional };
    let num_pos = egui::pos2((x_left + x_right) * 0.5, y_dim - 10.0);
    let font_id = egui::FontId::new(16.0, family);
    painter.text(num_pos, egui::Align2::CENTER_BOTTOM, "45", font_id.clone(), color);
    if dims.bold {
        painter.text(num_pos + egui::vec2(0.5, 0.0), egui::Align2::CENTER_BOTTOM, "45", font_id, color);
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

fn placeholder_template() -> StandardTemplate {
    let mut formats = BTreeMap::new();
    formats.insert("A4".to_string(), FormatSpec { short_mm: 210.0, long_mm: 297.0, default_orientation: Orientation::Portrait });
    let mut title_blocks = BTreeMap::new();
    title_blocks.insert(
        "form1".to_string(),
        TableTemplate { columns_mm: vec![185.0], rows_mm: vec![55.0], header_rows: 0, thin_h: Vec::new(), thin_v: Vec::new(), cells: Vec::new() },
    );
    StandardTemplate {
        name: String::new(),
        description: String::new(),
        default_format: "A4".to_string(),
        default_title_block: "form1".to_string(),
        chain_gap_mm: 0.0,
        margins_mm: Margins { left: 20.0, top: 5.0, right: 5.0, bottom: 5.0 },
        strokes_mm: Strokes { thick: 0.7, thin: 0.35 },
        text: DefaultText {
            font: DEFAULT_FONT_FAMILY.to_string(),
            slant: Slant::Slanted,
            bold: false,
            height_mm: 3.5,
            width_factor: 1.0,
            min_width_factor: 0.65,
        },
        dimensions: DimensionStyle::default(),
        layers: default_layers(),
        layer_assignments: LayerAssignments::default(),
        formats,
        multiples: None,
        title_blocks,
        tables: BTreeMap::new(),
        side_stamps: Vec::new(),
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

    #[test]
    fn counts_section_overrides_and_renders_all_sections_headless() {
        let root = std::env::temp_dir().join(format!("datum-drawing-editor-ui-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let eskd = datum_model::drawing::load_standard("ESKD", None).unwrap();
        let mut stp = eskd.clone();
        stp.name = "СТП-UI".into();
        stp.strokes_mm.thick = 0.85;
        stp.margins_mm.left = 25.0;
        stp.layers.get_mut("Размеры").unwrap().color = "#0000ff".into();
        stp.layer_assignments.dimension_text = "Текст".into();
        let stp_val = edited_standard(&json!(eskd), stp).unwrap();
        library::save_drawing_settings(&stp_val, None, Some(&root)).unwrap();

        let mut settings = DrawingSettings::new_state(Some(&root));
        let stp_idx = settings.library.entries.iter().position(|e| e.name() == "СТП-UI").unwrap();
        settings.select(stp_idx, false);
        assert_eq!(settings.section_overrides_count(DrawingSettingsSection::Layers), 3);
        assert_eq!(settings.section_overrides_count(DrawingSettingsSection::SheetFrame), 1);
        assert_eq!(settings.section_overrides_count(DrawingSettingsSection::Dimensions), 0);

        let i18n = I18n::default();
        let ctx = egui::Context::default();
        let mut state = Some(settings);
        for sec in [
            DrawingSettingsSection::Standard,
            DrawingSettingsSection::SheetFrame,
            DrawingSettingsSection::TitleBlock,
            DrawingSettingsSection::Layers,
            DrawingSettingsSection::Fonts,
            DrawingSettingsSection::Dimensions,
            DrawingSettingsSection::TechReq,
            DrawingSettingsSection::Tables,
        ] {
            if let Some(s) = state.as_mut() {
                s.section = sec;
            }
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    DrawingSettings::show(&mut state, ui, Some(&root), &i18n);
                });
            });
            out.textures_delta.clear();
        }
        std::fs::remove_dir_all(root).unwrap();
    }
}
