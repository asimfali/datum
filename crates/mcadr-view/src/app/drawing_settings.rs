use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use mcadr_drawing::font::{DEFAULT_FONT_FAMILY, GOST_HEIGHTS_MM, Slant};
use mcadr_drawing::pdf::PdfSettings;
use mcadr_drawing::rich_text::{ParagraphListKind, RichText, TextBlock, TextParagraph};
use mcadr_drawing::sheet::{
    BUILTIN_LINE_TYPES, ChainTightEnd, DefaultText, DimensionArrow, DimensionStyle, DrawingElement, FormatSpec, HatchStyle, LayerAssignments,
    LayerStyle, LeaderEnding, Margins, Orientation, SectionMarkStyle, SheetSpec, StandardTemplate, Strokes, TableTemplate, default_layers,
    format_hex_color, layout_table_pages, line_type_dash_mm, parse_hex_color,
};
use mcadr_model::drawing::{StandardProvenance, ValueOrigin, edited_standard, resolve_standard, updated_parent};
use mcadr_model::library::{self, Library, Source};
use serde_json::json;

use crate::i18n::I18n;
use crate::rich_text_editor::{TextBlockEditorState, show_text_block_editor};
use crate::table_designer::{TableDesignerState, show_table_designer};

#[derive(Clone, Copy, PartialEq, Eq)]
enum DrawingSettingsSection {
    ScreenColors,
    Standard,
    SheetFrame,
    TitleBlock,
    Layers,
    Fonts,
    Dimensions,
    Leaders,
    Hatch,
    SectionMark,
    TechReq,
    Tables,
    Pdf,
}

const APPEARANCE_SECTIONS: &[DrawingSettingsSection] = &[
    DrawingSettingsSection::SheetFrame,
    DrawingSettingsSection::TitleBlock,
    DrawingSettingsSection::Layers,
    DrawingSettingsSection::Fonts,
    DrawingSettingsSection::Dimensions,
    DrawingSettingsSection::Leaders,
    DrawingSettingsSection::Hatch,
    DrawingSettingsSection::SectionMark,
    DrawingSettingsSection::TechReq,
    DrawingSettingsSection::Tables,
    DrawingSettingsSection::Pdf,
];

impl DrawingSettingsSection {
    fn label(self, i18n: &I18n) -> String {
        match self {
            Self::ScreenColors => i18n.t("drawing-settings-screen-colors", "Personal screen colors").to_owned(),
            Self::Standard => i18n.t("drawing-settings-sec-standard", "Standard & parent").to_owned(),
            Self::SheetFrame => i18n.t("drawing-settings-sec-sheet", "Sheet & frame").to_owned(),
            Self::TitleBlock => i18n.t("drawing-settings-sec-title-block", "Title block").to_owned(),
            Self::Layers => i18n.t("drawing-settings-sec-layers", "Layers & assignments").to_owned(),
            Self::Fonts => i18n.t("drawing-settings-sec-fonts", "Fonts").to_owned(),
            Self::Dimensions => i18n.t("drawing-settings-sec-dimensions", "Dimensions").to_owned(),
            Self::Leaders => i18n.t("drawing-settings-sec-leaders", "Leaders & shelves").to_owned(),
            Self::Hatch => i18n.t("drawing-settings-sec-hatch", "Section hatching").to_owned(),
            Self::SectionMark => i18n.t("drawing-settings-sec-section-mark", "Section designation").to_owned(),
            Self::TechReq => i18n.t("drawing-settings-sec-text", "Text & notes").to_owned(),
            Self::Tables => i18n.t("drawing-settings-sec-tables", "Tables").to_owned(),
            Self::Pdf => i18n.t("drawing-settings-sec-pdf", "PDF output").to_owned(),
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
    screen_colors_dirty: bool,
    screen_colors_error: Option<String>,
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
            screen_colors_dirty: false,
            screen_colors_error: None,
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

    pub(super) fn show(
        state: &mut Option<Self>,
        ui: &mut egui::Ui,
        project: Option<&Path>,
        i18n: &I18n,
        screen_colors: &mut BTreeMap<String, [u8; 3]>,
        settings_path: Option<&Path>,
    ) -> bool {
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
        let valid_rules = state.draft.dimensions.valid_rules();
        let valid_leaders = state.draft.leaders.valid();
        let valid_hatch = state.draft.hatch.valid();
        let valid_section_mark = state.draft.section_mark.valid();
        let valid_pagination = state.draft.valid_pagination();
        let valid_pdf = state.draft.pdf.valid();
        let valid_margins = state.draft.margins_mm.is_valid();
        let valid_text = state.draft.text.is_valid();
        let valid_chain_gap = state.draft.chain_gap_mm.is_finite() && state.draft.chain_gap_mm >= 0.0;
        let valid_view_gap = state.draft.view_gap_mm.is_finite() && state.draft.view_gap_mm >= 0.0;
        let valid_layers = valid_layers(&state.draft);
        let can_save_name = !name_trimmed.is_empty()
            && ((name_trimmed == state.library.entries[state.selected].name() && state.library.entries[state.selected].source != Source::BuiltIn)
                || state.library.get(&name_trimmed).is_none());
        let all_valid = valid_strokes
            && valid_dimensions
            && valid_rules
            && valid_leaders
            && valid_hatch
            && valid_section_mark
            && valid_pagination
            && valid_pdf
            && valid_margins
            && valid_text
            && valid_chain_gap
            && valid_view_gap
            && valid_layers;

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
            save_clicked = ui
                .add_enabled(
                    state.section != DrawingSettingsSection::ScreenColors && all_valid && can_save_name,
                    egui::Button::new(i18n.t("drawing-settings-save", "Save standard")),
                )
                .clicked();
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
        if !valid_rules {
            ui.colored_label(
                ui.visuals().error_fg_color,
                i18n.t(
                    "drawing-settings-rules-error",
                    "Use positive offsets, spacing, text gap and rounding step, non-negative clearances, shelf angle between 0° and 90°, leader angle strictly between 30° and 90°.",
                ),
            );
        }
        if !valid_leaders {
            ui.colored_label(
                ui.visuals().error_fg_color,
                i18n.t(
                    "drawing-settings-leaders-error",
                    "Use positive leader text gap and dot diameter, and non-negative shelf overruns and minimum shelf length.",
                ),
            );
        }
        if !valid_hatch {
            ui.colored_label(
                ui.visuals().error_fg_color,
                i18n.t(
                    "drawing-settings-hatch-error",
                    "Hatch angle must be between -89° and 89° and not 0°. Step is 1–10 mm, narrow-wall fill threshold and text gap are 0–5 mm.",
                ),
            );
        }
        if !valid_section_mark {
            ui.colored_label(
                ui.visuals().error_fg_color,
                i18n.t(
                    "drawing-settings-section-mark-error",
                    "Section line stroke length must be 8–20 mm, offset 0–10 mm and less than the stroke length, stroke width, arrow, stem and letter height factors positive, and alphabet/excluded letters unique uppercase letters leaving at least one allowed letter.",
                ),
            );
        }
        if !valid_pagination {
            ui.colored_label(
                ui.visuals().error_fg_color,
                i18n.t("drawing-settings-pagination-error", "Choose a continuation title block and positive limits for height and row count."),
            );
        }
        if !valid_pdf {
            ui.colored_label(
                ui.visuals().error_fg_color,
                i18n.t("drawing-settings-pdf-error", "The PDF line width factor must be greater than 0 and less than 1."),
            );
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
        if !valid_view_gap {
            ui.colored_label(ui.visuals().error_fg_color, i18n.t("drawing-settings-view-gap-error", "View gap must be non-negative."));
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
        egui::Panel::left("drawing-settings-tree").resizable(true).default_size(195.0).min_size(150.0).show(ui, |ui| {
            egui::ScrollArea::vertical().id_salt("drawing-settings-tree-scroll").show(ui, |ui| {
                state.show_tree_item(ui, DrawingSettingsSection::Standard, state.section_overrides_count(DrawingSettingsSection::Standard), i18n);
                let header = i18n.t("drawing-settings-tree-appearance", "Appearance");
                egui::CollapsingHeader::new(header).default_open(true).show(ui, |ui| {
                    for &sec in APPEARANCE_SECTIONS {
                        let count = state.section_overrides_count(sec);
                        if state.only_overridden && count == 0 && state.section != sec {
                            continue;
                        }
                        state.show_tree_item(ui, sec, count, i18n);
                    }
                });
                ui.separator();
                state.show_tree_item(ui, DrawingSettingsSection::ScreenColors, screen_colors.len(), i18n);
            });
        });

        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::vertical().id_salt("drawing-settings-content").auto_shrink([false, false]).show(ui, |ui| match state.section {
                DrawingSettingsSection::ScreenColors => {
                    state.show_screen_colors(ui, i18n, screen_colors, settings_path);
                }
                DrawingSettingsSection::Standard => {
                    accept_parent = state.show_standard_section(ui, i18n);
                }
                DrawingSettingsSection::SheetFrame => state.show_sheet_frame_section(ui, i18n),
                DrawingSettingsSection::TitleBlock => state.show_title_block_section(ui, i18n),
                DrawingSettingsSection::Layers => state.show_layers_section(ui, i18n),
                DrawingSettingsSection::Fonts => state.show_fonts_section(ui, i18n),
                DrawingSettingsSection::Dimensions => state.show_dimensions_section(ui, i18n),
                DrawingSettingsSection::Leaders => state.show_leaders_section(ui, i18n),
                DrawingSettingsSection::Hatch => state.show_hatch_section(ui, i18n),
                DrawingSettingsSection::SectionMark => state.show_section_mark_section(ui, i18n),
                DrawingSettingsSection::TechReq => state.show_tech_req_section(ui, i18n),
                DrawingSettingsSection::Tables => state.show_tables_section(ui, i18n),
                DrawingSettingsSection::Pdf => state.show_pdf_section(ui, i18n),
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

    fn show_screen_colors(&mut self, ui: &mut egui::Ui, i18n: &I18n, colors: &mut BTreeMap<String, [u8; 3]>, path: Option<&Path>) {
        ui.label(
            i18n.t(
                "drawing-settings-screen-hint",
                "These colors apply to all drawings on this screen. The standard, document and PDF stay unchanged.",
            ),
        );
        let follow = i18n.t("drawing-settings-screen-follow", "Use standard");
        egui::Grid::new("drawing-screen-colors").num_columns(3).spacing([10.0, 6.0]).show(ui, |ui| {
            for &element in LayerAssignments::ALL_ELEMENTS {
                let key = LayerAssignments::field_key(element);
                ui.label(element_label(element, i18n));
                let mut rgb = colors.get(key).copied().unwrap_or_else(|| self.draft.resolved_layer(element).color);
                if ui.color_edit_button_srgb(&mut rgb).changed() {
                    colors.insert(key.into(), rgb);
                    self.screen_colors_dirty = true;
                }
                if ui.add_enabled(colors.contains_key(key), egui::Button::new(follow)).clicked() {
                    colors.remove(key);
                    self.screen_colors_dirty = true;
                }
                ui.end_row();
            }
        });
        if ui.add_enabled(!colors.is_empty(), egui::Button::new(i18n.t("drawing-settings-screen-clear", "Reset all screen colors"))).clicked() {
            colors.clear();
            self.screen_colors_dirty = true;
        }
        // Apply each drag live, but write the settings file only once on release.
        if self.screen_colors_dirty && !ui.input(|input| input.pointer.any_down()) {
            self.screen_colors_dirty = false;
            self.screen_colors_error = match path {
                Some(path) => crate::settings::save_screen_colors(path, colors).err(),
                None => Some(i18n.t("presets-no-file", "The settings file is not found").to_owned()),
            };
        }
        if let Some(error) = &self.screen_colors_error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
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
        let changed_fields = |section: &str, values: serde_json::Value| {
            values.as_object().into_iter().flatten().filter(|(key, value)| prov.is_overridden(&[section, key], value)).count()
        };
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
                prov.is_overridden(&["view_gap_mm"], &json!(d.view_gap_mm)),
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
            DrawingSettingsSection::Dimensions => changed_fields("dimensions", json!(d.dimensions)),
            DrawingSettingsSection::Leaders => changed_fields("leaders", json!(d.leaders)),
            DrawingSettingsSection::Hatch => changed_fields("hatch", json!(d.hatch)),
            DrawingSettingsSection::SectionMark => changed_fields("section_mark", json!(d.section_mark)),
            DrawingSettingsSection::Pdf => changed_fields("pdf", json!(d.pdf)),
            DrawingSettingsSection::Tables => {
                let changed = d.tables.iter().filter(|(k, v)| prov.table_origin("tables", k, v) == ValueOrigin::Overridden).count();
                let removed = prov.base_template().map_or(0, |base| base.tables.keys().filter(|k| !d.tables.contains_key(*k)).count());
                changed + removed + changed_fields("table_pagination", json!(d.table_pagination))
            }
            DrawingSettingsSection::TechReq | DrawingSettingsSection::ScreenColors => 0,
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
        let view_gap_origin = self.field_origin(&["view_gap_mm"], &json!(self.draft.view_gap_mm));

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
            if show_param_row(
                ui,
                i18n.t("drawing-settings-view-gap", "View gap, mm"),
                view_gap_origin.as_ref(),
                self.only_overridden,
                &mut shown,
                i18n,
                |ui| {
                    ui.add(crate::number::drag(&mut self.draft.view_gap_mm).speed(0.5).range(0.0..=200.0));
                },
            ) && let Some(b) = &base
            {
                self.draft.view_gap_mm = b.view_gap_mm;
            }
        });
        for name in &formats {
            for (key, label, orientation) in [
                ("portrait_centers", i18n.t("drawing-orientation-portrait", "Portrait"), Orientation::Portrait),
                ("landscape_centers", i18n.t("drawing-orientation-landscape", "Landscape"), Orientation::Landscape),
            ] {
                let Some(mut centers) = self.draft.formats[name].centers(Some(orientation)) else { continue };
                let origin = self.field_origin(&["formats", name, key], &json!(centers));
                if self.only_overridden && origin != Some(ValueOrigin::Overridden) {
                    continue;
                }
                shown = true;
                ui.collapsing(format!("{name} · {label} · {}", i18n.t("drawing-view-centers", "View centers, mm")), |ui| {
                    if let Some(origin) = &origin {
                        show_origin_badge(ui, origin, i18n);
                        if *origin == ValueOrigin::Overridden
                            && ui.small_button(i18n.t("drawing-settings-inherit", "Inherit")).clicked()
                            && let Some(original) = base.as_ref().and_then(|b| b.formats.get(name))
                        {
                            centers = original.centers(Some(orientation)).unwrap_or(centers);
                        }
                    }
                    for (caption, coords) in [
                        (i18n.t("drawing-center-single", "Single"), centers.single.as_mut_slice()),
                        (i18n.t("drawing-center-horizontal", "Horizontal pair"), centers.horizontal.as_mut_slice()),
                        (i18n.t("drawing-center-vertical", "Vertical pair"), centers.vertical.as_mut_slice()),
                        (i18n.t("drawing-center-triple", "Three views"), centers.triple.as_mut_slice()),
                    ] {
                        ui.label(caption);
                        ui.horizontal_wrapped(|ui| {
                            for coord in coords {
                                ui.add(crate::number::drag(coord).speed(0.5));
                            }
                        });
                    }
                });
                if let Some(fmt) = self.draft.formats.get_mut(name) {
                    match orientation {
                        Orientation::Portrait => fmt.portrait_centers = Some(centers),
                        Orientation::Landscape => fmt.landscape_centers = Some(centers),
                    }
                }
            }
        }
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
        draw_layers_preview(ui, &self.draft.layers, PdfSettings::default(), i18n);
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
        let h = self.draft.text.height_mm;
        let mut grid = RuleGrid {
            i18n,
            provenance: self.provenance.as_ref(),
            only_overridden: self.only_overridden,
            section: "dimensions",
            draft: &mut self.draft.dimensions,
            parent: self.provenance.as_ref().and_then(StandardProvenance::base_template).map(|t| t.dimensions),
            shown: false,
        };
        show_param_grid("drawing-dimensions-grid", ui, i18n, |ui| {
            grid.row(
                ui,
                "bold",
                i18n.t("drawing-settings-dimension-bold", "Bold dimension numbers"),
                |d| &mut d.bold,
                |ui, v| {
                    ui.checkbox(v, "");
                },
            );
            grid.row(ui, "arrow_length_mm", i18n.t("drawing-settings-arrow-length", "Arrow length, mm"), |d| &mut d.arrow_length_mm, edit_distance);
            grid.row(ui, "arrow_width_mm", i18n.t("drawing-settings-arrow-width", "Arrow width, mm"), |d| &mut d.arrow_width_mm, edit_distance);
            let arrow_angle = grid.draft.arrow_angle_deg();
            if arrow_angle.is_finite() {
                ui.label(i18n.t("drawing-settings-arrow-angle", "Apex angle"));
                ui.weak(format!("{arrow_angle:.1}°"));
                ui.label("");
                ui.label("");
                ui.end_row();
            }
            grid.row(
                ui,
                "arrow",
                i18n.t("drawing-settings-arrow", "Arrow shape"),
                |d| &mut d.arrow,
                |ui, v| {
                    let filled = i18n.t("drawing-settings-arrow-filled", "Filled triangle");
                    let outline = i18n.t("drawing-settings-arrow-outline", "Outline triangle");
                    let selected = match v {
                        DimensionArrow::FilledTriangle => filled,
                        DimensionArrow::OutlineTriangle => outline,
                    };
                    egui::ComboBox::from_id_salt("dimension-arrow").selected_text(selected).show_ui(ui, |ui| {
                        ui.selectable_value(v, DimensionArrow::FilledTriangle, filled);
                        ui.selectable_value(v, DimensionArrow::OutlineTriangle, outline);
                    });
                },
            );
            grid.row(
                ui,
                "first_offset_mm",
                i18n.t("drawing-settings-first-offset", "First line, minimum offset, mm"),
                |d| &mut d.first_offset_mm,
                edit_distance,
            );
            grid.row(ui, "spacing_mm", i18n.t("drawing-settings-spacing", "Line spacing, mm"), |d| &mut d.spacing_mm, edit_distance);
            let current = *grid.draft;
            grid.row(
                ui,
                "extension_mm",
                i18n.t("drawing-settings-extension", "Extension beyond line, mm"),
                |d| &mut d.extension_mm,
                |ui, v| edit_limit(ui, v, current.extension(h), i18n, edit_distance),
            );
            grid.row(
                ui,
                "extension_gap_mm",
                i18n.t("drawing-settings-extension-gap", "Gap from contour to extension, mm"),
                |d| &mut d.extension_gap_mm,
                edit_distance,
            );
            grid.row(
                ui,
                "text_gap_mm",
                i18n.t("drawing-settings-text-gap", "Number gap, mm"),
                |d| &mut d.text_gap_mm,
                |ui, v| edit_limit(ui, v, current.text_gap(h), i18n, edit_distance),
            );
            grid.row(
                ui,
                "text_side_gap_mm",
                i18n.t("drawing-settings-text-side-gap", "Side clearance of number, mm"),
                |d| &mut d.text_side_gap_mm,
                |ui, v| edit_limit(ui, v, current.text_side_gap(h), i18n, edit_distance),
            );
            grid.row(
                ui,
                "arrow_gap_mm",
                i18n.t("drawing-settings-arrow-gap", "Clearance between arrows, mm"),
                |d| &mut d.arrow_gap_mm,
                |ui, v| edit_limit(ui, v, current.arrow_gap(), i18n, edit_distance),
            );
            grid.row(
                ui,
                "outside_arrow_tail_mm",
                i18n.t("drawing-settings-outside-arrow-tail", "Tail behind outside arrow, mm"),
                |d| &mut d.outside_arrow_tail_mm,
                |ui, v| edit_limit(ui, v, current.outside_arrow_tail(), i18n, edit_distance),
            );
            grid.row(
                ui,
                "outside_text_offset_mm",
                i18n.t("drawing-settings-outside-text-offset", "Offset to outside number, mm"),
                |d| &mut d.outside_text_offset_mm,
                |ui, v| edit_limit(ui, v, current.outside_text_offset(h), i18n, edit_distance),
            );
            grid.row(
                ui,
                "outside_line_overrun_mm",
                i18n.t("drawing-settings-outside-line-overrun", "Line overrun past outside number, mm"),
                |d| &mut d.outside_line_overrun_mm,
                |ui, v| edit_limit(ui, v, current.outside_line_overrun(h), i18n, edit_distance),
            );
            grid.row(
                ui,
                "broken_past_center_mm",
                i18n.t("drawing-settings-broken-past-center", "Broken line past center, mm"),
                |d| &mut d.broken_past_center_mm,
                |ui, v| edit_limit(ui, v, current.broken_past_center(), i18n, edit_distance),
            );
            grid.row(
                ui,
                "chain_tight_end",
                i18n.t("drawing-settings-chain-tight-end", "Tight chain junction mark"),
                |d| &mut d.chain_tight_end,
                |ui, v| {
                    let dot = i18n.t("drawing-settings-mark-dot", "Dot");
                    let tick = i18n.t("drawing-settings-mark-tick", "Tick 45°");
                    let selected = match v {
                        ChainTightEnd::Dot => dot,
                        ChainTightEnd::Tick => tick,
                    };
                    egui::ComboBox::from_id_salt("dimension-chain-end").selected_text(selected).show_ui(ui, |ui| {
                        ui.selectable_value(v, ChainTightEnd::Dot, dot);
                        ui.selectable_value(v, ChainTightEnd::Tick, tick);
                    });
                },
            );
            grid.row(
                ui,
                "dot_diameter_mm",
                i18n.t("drawing-settings-dot-diameter", "Dot diameter / tick length, mm"),
                |d| &mut d.dot_diameter_mm,
                |ui, v| edit_limit(ui, v, current.dot_diameter(), i18n, edit_distance),
            );
            grid.row(
                ui,
                "stagger_gap_mm",
                i18n.t("drawing-settings-stagger-gap", "Stagger up to spacing, mm"),
                |d| &mut d.stagger_gap_mm,
                |ui, v| edit_limit(ui, v, current.stagger_gap(h), i18n, edit_distance),
            );
            grid.row(ui, "shelf_angle_deg", i18n.t("drawing-settings-shelf-angle", "Shelf threshold, °"), |d| &mut d.shelf_angle_deg, edit_distance);
            grid.row(ui, "leader_angle_deg", i18n.t("drawing-settings-leader-angle", "Leader angle, °"), |d| &mut d.leader_angle_deg, edit_distance);
            grid.row(
                ui,
                "decimals",
                i18n.t("drawing-settings-decimals", "Decimal places (0–6)"),
                |d| &mut d.decimals,
                |ui, v| {
                    ui.add(crate::number::drag(v).range(0..=6));
                },
            );
            let precision = libm::pow(10., -f64::from(grid.draft.decimals));
            grid.row(
                ui,
                "rounding_mm",
                i18n.t("drawing-settings-rounding", "Rounding step, mm"),
                |d| &mut d.rounding_mm,
                |ui, v| {
                    edit_limit(ui, v, precision, i18n, |ui, n| {
                        ui.add(crate::number::drag(n).speed(precision).max_decimals(6));
                    })
                },
            );
        });
        if !grid.shown {
            ui.weak(i18n.t("drawing-settings-no-overrides", "No overridden fields in this section."));
        }
        ui.separator();
        if self.draft.dimensions.valid_arrow_size() && self.draft.dimensions.valid_rules() && self.draft.leaders.valid() && self.draft.text.is_valid()
        {
            draw_dimension_preview(ui, &self.draft, i18n);
        }
    }

    fn show_leaders_section(&mut self, ui: &mut egui::Ui, i18n: &I18n) {
        let h = self.draft.text.height_mm;
        let arrow_width = self.draft.dimensions.arrow_width_mm;
        let mut grid = RuleGrid {
            i18n,
            provenance: self.provenance.as_ref(),
            only_overridden: self.only_overridden,
            section: "leaders",
            draft: &mut self.draft.leaders,
            parent: self.provenance.as_ref().and_then(StandardProvenance::base_template).map(|t| t.leaders),
            shown: false,
        };
        show_param_grid("drawing-leaders-grid", ui, i18n, |ui| {
            let current = *grid.draft;
            grid.row(
                ui,
                "text_gap_mm",
                i18n.t("drawing-settings-leader-text-gap", "Gap between text and shelf, mm"),
                |l| &mut l.text_gap_mm,
                |ui, v| edit_limit(ui, v, current.text_gap(h), i18n, edit_distance),
            );
            grid.row(
                ui,
                "shelf_overrun_left_mm",
                i18n.t("drawing-settings-leader-overrun-left", "Shelf overrun left, mm"),
                |l| &mut l.shelf_overrun_left_mm,
                |ui, v| edit_limit(ui, v, current.shelf_overrun_left(h), i18n, edit_distance),
            );
            grid.row(
                ui,
                "shelf_overrun_right_mm",
                i18n.t("drawing-settings-leader-overrun-right", "Shelf overrun right, mm"),
                |l| &mut l.shelf_overrun_right_mm,
                |ui, v| edit_limit(ui, v, current.shelf_overrun_right(h), i18n, edit_distance),
            );
            grid.row(
                ui,
                "min_shelf_length_mm",
                i18n.t("drawing-settings-leader-min-shelf", "Minimum shelf length, mm"),
                |l| &mut l.min_shelf_length_mm,
                edit_distance,
            );
            grid.row(
                ui,
                "ending",
                i18n.t("drawing-settings-leader-ending", "Leader ending"),
                |l| &mut l.ending,
                |ui, v| {
                    let arrow = i18n.t("drawing-settings-leader-ending-arrow", "Arrow");
                    let dot = i18n.t("drawing-settings-mark-dot", "Dot");
                    let selected = match v {
                        LeaderEnding::Arrow => arrow,
                        LeaderEnding::Dot => dot,
                    };
                    egui::ComboBox::from_id_salt("leader-ending").selected_text(selected).show_ui(ui, |ui| {
                        ui.selectable_value(v, LeaderEnding::Arrow, arrow);
                        ui.selectable_value(v, LeaderEnding::Dot, dot);
                    });
                },
            );
            grid.row(
                ui,
                "dot_diameter_mm",
                i18n.t("drawing-settings-leader-dot-diameter", "Leader dot diameter, mm"),
                |l| &mut l.dot_diameter_mm,
                |ui, v| edit_limit(ui, v, current.dot_diameter(arrow_width), i18n, edit_distance),
            );
        });
        if !grid.shown {
            ui.weak(i18n.t("drawing-settings-no-overrides", "No overridden fields in this section."));
        }
        ui.separator();
        if self.draft.dimensions.valid_arrow_size() && self.draft.dimensions.valid_rules() && self.draft.leaders.valid() && self.draft.text.is_valid()
        {
            draw_dimension_preview(ui, &self.draft, i18n);
        }
    }

    fn show_hatch_section(&mut self, ui: &mut egui::Ui, i18n: &I18n) {
        let mut grid = RuleGrid {
            i18n,
            provenance: self.provenance.as_ref(),
            only_overridden: self.only_overridden,
            section: "hatch",
            draft: &mut self.draft.hatch,
            parent: self.provenance.as_ref().and_then(StandardProvenance::base_template).map(|t| t.hatch),
            shown: false,
        };
        show_param_grid("drawing-hatch-grid", ui, i18n, |ui| {
            grid.row(
                ui,
                "angle_deg",
                i18n.t("drawing-settings-hatch-angle", "Hatch angle, °"),
                |h| &mut h.angle_deg,
                |ui, v| {
                    ui.add(crate::number::drag(v).speed(1.0).range(-89.0..=89.0));
                },
            );
            grid.row(
                ui,
                "step_mm",
                i18n.t("drawing-settings-hatch-step", "Hatch step, mm"),
                |h| &mut h.step_mm,
                |ui, v| {
                    ui.add(crate::number::drag(v).speed(0.1).range(1.0..=10.0).min_decimals(1).max_decimals(6));
                },
            );
            grid.row(
                ui,
                "narrow_fill_mm",
                i18n.t("drawing-settings-hatch-narrow", "Narrow wall fill threshold, mm"),
                |h| &mut h.narrow_fill_mm,
                |ui, v| {
                    ui.add(crate::number::drag(v).speed(0.1).range(0.0..=5.0).min_decimals(1).max_decimals(6));
                },
            );
            grid.row(
                ui,
                "text_gap_mm",
                i18n.t("drawing-settings-hatch-text-gap", "Text clearance, mm"),
                |h| &mut h.text_gap_mm,
                |ui, v| {
                    ui.add(crate::number::drag(v).speed(0.1).range(0.0..=5.0).min_decimals(1).max_decimals(6));
                },
            );
        });
        if !grid.shown {
            ui.weak(i18n.t("drawing-settings-no-overrides", "No overridden fields in this section."));
        }
    }

    fn show_section_mark_section(&mut self, ui: &mut egui::Ui, i18n: &I18n) {
        let mut grid = RuleGrid {
            i18n,
            provenance: self.provenance.as_ref(),
            only_overridden: self.only_overridden,
            section: "section_mark",
            draft: &mut self.draft.section_mark,
            parent: self.provenance.as_ref().and_then(StandardProvenance::base_template).map(|t| t.section_mark.clone()),
            shown: false,
        };
        show_param_grid("drawing-section-mark-grid", ui, i18n, |ui| {
            grid.row(
                ui,
                "stroke_length_mm",
                i18n.t("drawing-settings-section-mark-stroke-length", "End stroke length, mm"),
                |m| &mut m.stroke_length_mm,
                |ui, v| {
                    ui.add(crate::number::drag(v).speed(0.5).range(8.0..=20.0).min_decimals(1).max_decimals(6));
                },
            );
            grid.row(
                ui,
                "stroke_width_factor",
                i18n.t("drawing-settings-section-mark-stroke-width", "Stroke width factor"),
                |m| &mut m.stroke_width_factor,
                |ui, v| {
                    ui.add(crate::number::drag(v).speed(0.05).min_decimals(2).max_decimals(6));
                },
            );
            grid.row(
                ui,
                "offset_mm",
                i18n.t("drawing-settings-section-mark-offset", "Stroke offset, mm"),
                |m| &mut m.offset_mm,
                |ui, v| {
                    ui.add(crate::number::drag(v).speed(0.1).range(0.0..=10.0).min_decimals(1).max_decimals(6));
                },
            );
            grid.row(
                ui,
                "arrow_length_mm",
                i18n.t("drawing-settings-section-mark-arrow-length", "Arrow length, mm"),
                |m| &mut m.arrow_length_mm,
                |ui, v| {
                    ui.add(crate::number::drag(v).speed(0.1).min_decimals(1).max_decimals(6));
                },
            );
            grid.row(
                ui,
                "arrow_width_mm",
                i18n.t("drawing-settings-section-mark-arrow-width", "Arrow width, mm"),
                |m| &mut m.arrow_width_mm,
                |ui, v| {
                    ui.add(crate::number::drag(v).speed(0.05).min_decimals(2).max_decimals(6));
                },
            );
            grid.row(
                ui,
                "arrow_stem_mm",
                i18n.t("drawing-settings-section-mark-arrow-stem", "Arrow stem length, mm"),
                |m| &mut m.arrow_stem_mm,
                |ui, v| {
                    ui.add(crate::number::drag(v).speed(0.1).min_decimals(1).max_decimals(6));
                },
            );
            grid.row(
                ui,
                "letter_height_factor",
                i18n.t("drawing-settings-section-mark-letter-height", "Letter height factor"),
                |m| &mut m.letter_height_factor,
                |ui, v| {
                    ui.add(crate::number::drag(v).speed(0.05).min_decimals(2).max_decimals(6));
                },
            );
            grid.row(
                ui,
                "alphabet",
                i18n.t("drawing-settings-section-mark-alphabet", "Designation alphabet"),
                |m| &mut m.alphabet,
                |ui, v| {
                    ui.add(egui::TextEdit::singleline(v).desired_width(220.0));
                },
            );
            grid.row(
                ui,
                "excluded_letters",
                i18n.t("drawing-settings-section-mark-excluded", "Excluded letters"),
                |m| &mut m.excluded_letters,
                |ui, v| {
                    ui.add(egui::TextEdit::singleline(v).desired_width(220.0));
                },
            );
        });
        if !grid.shown {
            ui.weak(i18n.t("drawing-settings-no-overrides", "No overridden fields in this section."));
        }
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

    fn show_pdf_section(&mut self, ui: &mut egui::Ui, i18n: &I18n) {
        ui.label(
            i18n.t(
                "drawing-settings-pdf-hint",
                "These defaults apply to each PDF export. A one-time choice at export leaves the standard unchanged.",
            ),
        );
        let mut grid = RuleGrid {
            i18n,
            provenance: self.provenance.as_ref(),
            only_overridden: self.only_overridden,
            section: "pdf",
            draft: &mut self.draft.pdf,
            parent: self.provenance.as_ref().and_then(StandardProvenance::base_template).map(|t| t.pdf),
            shown: false,
        };
        show_param_grid("drawing-pdf-grid", ui, i18n, |ui| {
            grid.row(
                ui,
                "monochrome",
                i18n.t("pdf-monochrome", "Monochrome"),
                |p| &mut p.monochrome,
                |ui, v| {
                    ui.checkbox(v, "");
                },
            );
            grid.row(
                ui,
                "thin_lines",
                i18n.t("pdf-thin-lines", "Thin lines"),
                |p| &mut p.thin_lines,
                |ui, v| {
                    ui.checkbox(v, "");
                },
            );
            grid.row(
                ui,
                "thin_factor",
                i18n.t("drawing-settings-pdf-factor", "Width factor for thin lines"),
                |p| &mut p.thin_factor,
                |ui, v| {
                    ui.add(crate::number::drag(v).speed(0.01).min_decimals(2).max_decimals(6));
                },
            );
        });
        if !grid.shown {
            ui.weak(i18n.t("drawing-settings-no-overrides", "No overridden fields in this section."));
        }
        if self.draft.pdf.valid() {
            ui.separator();
            draw_layers_preview(ui, &self.draft.layers, self.draft.pdf, i18n);
        }
    }

    fn show_tables_section(&mut self, ui: &mut egui::Ui, i18n: &I18n) {
        ui.strong(i18n.t("drawing-settings-pagination", "Table continuation"));
        let mut grid = RuleGrid {
            i18n,
            provenance: self.provenance.as_ref(),
            only_overridden: self.only_overridden,
            section: "table_pagination",
            draft: &mut self.draft.table_pagination,
            parent: self.provenance.as_ref().and_then(StandardProvenance::base_template).map(|t| t.table_pagination.clone()),
            shown: false,
        };
        show_param_grid("drawing-pagination-grid", ui, i18n, |ui| {
            grid.row(
                ui,
                "max_height_mm",
                i18n.t("drawing-settings-page-height", "Maximum table height, mm"),
                |p| &mut p.max_height_mm,
                |ui, v| edit_limit(ui, v, 100., i18n, edit_distance),
            );
            grid.row(
                ui,
                "max_body_rows",
                i18n.t("drawing-settings-page-rows", "Maximum rows excluding header"),
                |p| &mut p.max_body_rows,
                |ui, v| {
                    edit_limit(ui, v, 20, i18n, |ui, n| {
                        ui.add(crate::number::drag(n));
                    })
                },
            );
            grid.row(
                ui,
                "repeat_header",
                i18n.t("drawing-settings-repeat-header", "Repeat header"),
                |p| &mut p.repeat_header,
                |ui, v| {
                    ui.checkbox(v, "");
                },
            );
            grid.row(
                ui,
                "continuation_title_block",
                i18n.t("drawing-settings-continuation-form", "Continuation title block"),
                |p| &mut p.continuation_title_block,
                |ui, v| {
                    egui::ComboBox::from_id_salt("drawing-continuation-form").selected_text(v.as_str()).show_ui(ui, |ui| {
                        for name in self.draft.title_blocks.keys() {
                            ui.selectable_value(v, name.clone(), name);
                        }
                    });
                },
            );
        });
        if grid.shown {
            show_pagination_example(ui, &self.draft, i18n);
        } else {
            ui.weak(i18n.t("drawing-settings-no-pagination-overrides", "Table continuation follows the parent standard."));
        }
        ui.separator();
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

/// Per-field provenance, filtering and reset for standard rules.
struct RuleGrid<'a, T> {
    i18n: &'a I18n,
    provenance: Option<&'a StandardProvenance>,
    only_overridden: bool,
    section: &'static str,
    draft: &'a mut T,
    parent: Option<T>,
    shown: bool,
}

impl<T> RuleGrid<'_, T> {
    fn row<V: serde::Serialize + Clone>(
        &mut self,
        ui: &mut egui::Ui,
        key: &str,
        label: &str,
        field: fn(&mut T) -> &mut V,
        edit: impl FnOnce(&mut egui::Ui, &mut V),
    ) {
        let value = field(self.draft);
        let origin = self.provenance.map(|p| p.origin(&[self.section, key], &json!(value)));
        if show_param_row(ui, label, origin.as_ref(), self.only_overridden, &mut self.shown, self.i18n, |ui| edit(ui, value))
            && let Some(parent) = &mut self.parent
        {
            value.clone_from(field(parent));
        }
    }
}

fn edit_distance(ui: &mut egui::Ui, n: &mut f64) {
    ui.add(crate::number::drag(n).speed(0.1).min_decimals(1).max_decimals(6));
}

fn edit_limit<T: Copy>(ui: &mut egui::Ui, value: &mut Option<T>, initial: T, i18n: &I18n, edit: impl FnOnce(&mut egui::Ui, &mut T)) {
    ui.horizontal(|ui| {
        let mut automatic = value.is_none();
        if ui.checkbox(&mut automatic, i18n.t("drawing-settings-auto", "Auto")).changed() {
            *value = (!automatic).then_some(initial);
        }
        if let Some(number) = value {
            edit(ui, number);
        }
    });
}

fn show_pagination_example(ui: &mut egui::Ui, template: &StandardTemplate, i18n: &I18n) {
    let spec = SheetSpec { format: template.default_format.clone(), orientation: None, title_block: None, gap_mm: None, properties: BTreeMap::new() };
    let sample =
        TableTemplate { columns_mm: vec![30.], rows_mm: vec![8.; 61], header_rows: 1, thin_h: Vec::new(), thin_v: Vec::new(), cells: Vec::new() };
    ui.weak(i18n.t("drawing-settings-pagination-auto", "Auto uses the available height above the title block."));
    ui.horizontal_wrapped(|ui| {
        ui.label(&template.default_format);
        ui.label(i18n.t("drawing-settings-pagination-example", "60 rows + header, 8 mm each. Body rows per sheet"));
        match layout_table_pages(template, &spec, &sample) {
            Ok(pages) => {
                let counts = pages.iter().map(|p| (p.rows_mm.len() - p.header_rows).to_string()).collect::<Vec<_>>().join(" + ");
                ui.strong(counts);
            }
            Err(_) => {
                ui.colored_label(
                    ui.visuals().error_fg_color,
                    i18n.t("drawing-settings-pagination-fit", "The sample does not fit. Check the limits and continuation form."),
                );
            }
        }
    });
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
        "{} ({w_mm:.0}×{h_mm:.0} мм), отступы: Л {:.1}, В {:.1}, П {:.1}, Н {:.1} мм, зазор видов {:.1} мм",
        draft.default_format, m.left, m.top, m.right, m.bottom, draft.view_gap_mm
    ));
}

fn draw_layers_preview(ui: &mut egui::Ui, layers: &BTreeMap<String, LayerStyle>, pdf: PdfSettings, i18n: &I18n) {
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
    let px_per_mm = 6.0_f32;
    let x_start = rect.min.x + 115.0;
    let x_end = rect.min.x + 295.0;
    let paper = egui::Rect::from_x_y_ranges(x_start - 4.0..=x_end + 4.0, rect.y_range());
    painter.rect_filled(paper, 0.0, egui::Color32::WHITE);

    for (idx, (name, layer)) in layers.iter().enumerate() {
        let y = rect.min.y + 14.0 + idx as f32 * row_h;
        painter.text(egui::pos2(rect.min.x + 4.0, y), egui::Align2::LEFT_CENTER, name, font.clone(), text_color);

        let [r, g, b] = pdf.color(parse_hex_color(&layer.color).unwrap_or_default());
        let width_mm = layer.width_mm * pdf.width_scale();
        let stroke = egui::Stroke::new(width_mm as f32 * px_per_mm, egui::Color32::from_rgb(r, g, b));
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
        painter.text(
            egui::pos2(x_end + 10.0, y),
            egui::Align2::LEFT_CENTER,
            format!("{} {}", egui::emath::format_with_decimals_in_range(width_mm, 2..=6), i18n.t("drawing-settings-unit-mm", "mm")),
            font.clone(),
            text_color,
        );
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

fn draw_dimension_preview(ui: &mut egui::Ui, draft: &StandardTemplate, i18n: &I18n) {
    use mcadr_drawing::dimension::{DimensionEnd, LinearDimension, LinearDirection, LinearMark};
    use mcadr_drawing::pdf::Geometry;
    use mcadr_drawing::sheet::SheetRect;
    let dims = draft.dimensions;
    let h = draft.text.height_mm;
    let style = mcadr_drawing::font::TextStyle {
        font: draft.text.font.clone(),
        slant: draft.text.slant,
        bold: dims.bold,
        width_factor: draft.text.width_factor,
        ..crate::fonts::drawing_style(h)
    };
    let Some(face) = crate::fonts::store().and_then(|fonts| fonts.resolve_style(&style).ok()) else {
        ui.weak(i18n.t("drawing-settings-no-face", "Preview unavailable for this font."));
        return;
    };

    // Exercise staggered numbers, a shelf on a steep line, outside arrows and a tight chain.
    let first = dims.first_offset();
    let next = first + dims.spacing_mm;
    let height = (next + dims.extension(h).max(h + dims.text_gap(h)) + 7.).max(34.);
    let frame = SheetRect { x: 0., y: 0., w: 128., h: height };
    let width_mm = draft.resolved_layer(DrawingElement::DimensionLine).width_mm;
    let mut strokes = Vec::new();
    let mut masks = Vec::new();
    let mut labels = Vec::new();
    let stagger = dims.spacing_mm <= dims.stagger_gap(h);
    let mut add = |anchors, placement, direction, nominal_mm, side, ends: [DimensionEnd; 2]| {
        let sample = LinearDimension { anchors, placement, direction, nominal_mm, mark: LinearMark::Plain, reference: false };
        let Some(line) = sample.line() else { return };
        let start = strokes.len();
        let mut layout = line.layout(ends, dims, width_mm, &style, face, &mut strokes);
        if stagger {
            layout.number.set_stagger(side);
        }
        if let Some(text) =
            layout.number.with_leaders(draft.leaders).place(face, width_mm, frame, &[], &[], start..strokes.len(), &mut strokes, &mut masks)
        {
            labels.push(text);
        }
    };
    for (span, level, side) in [(26.847, first, -1.), (45.123456, next, 1.)] {
        add([[30. - span / 2., 3.], [30. + span / 2., 3.]], [30., 3. + level], LinearDirection::Horizontal, span, side, [DimensionEnd::Arrow; 2]);
    }
    add([[63., 23.], [73., 3.]], [78., 18.], LinearDirection::Aligned, libm::hypot(10., 20.), 0., [DimensionEnd::Arrow; 2]);
    add([[93., 3.], [97., 3.]], [95., 3. + first], LinearDirection::Horizontal, 4., 0., [DimensionEnd::Arrow; 2]);
    // Tight two-span chain to preview Dot / Tick 45° junction mark.
    add([[108., 3.], [112., 3.]], [110., 3. + first], LinearDirection::Horizontal, 4., 0., [DimensionEnd::Arrow, DimensionEnd::Dot]);
    add([[112., 3.], [116., 3.]], [114., 3. + first], LinearDirection::Horizontal, 4., 0., [DimensionEnd::SharedDot, DimensionEnd::Arrow]);
    ui.label(i18n.t("drawing-settings-preview", "Preview"));
    let scale = (ui.available_width() / frame.w as f32).min(5.).min(230. / frame.h as f32);
    if !scale.is_finite() || scale <= 0. {
        return;
    }
    let (rect, _) = ui.allocate_exact_size(egui::vec2(frame.w as f32, frame.h as f32) * scale, egui::Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 0., egui::Color32::WHITE);
    let point = |[x, y]: [f64; 2]| rect.left_bottom() + egui::vec2(x as f32, -(y as f32)) * scale;
    let pen = |el| {
        let layer = draft.resolved_layer(el);
        let [r, g, b] = layer.color;
        egui::Stroke::new((layer.width_mm as f32 * scale).max(0.5), egui::Color32::from_rgb(r, g, b))
    };
    for stroke in strokes {
        let line = pen(stroke.element);
        match stroke.geometry {
            Geometry::Line { from, to } if from == to && stroke.round_caps => {
                painter.circle_filled(point(from), (stroke.width_mm as f32 * 0.5 * scale).max(1.0), line.color);
            }
            Geometry::Line { from, to } => {
                painter.line_segment([point(from), point(to)], line);
            }
            Geometry::Triangle { points } => {
                painter.add(egui::Shape::convex_polygon(points.map(point).to_vec(), line.color, egui::Stroke::NONE));
            }
            Geometry::Arc { center, radius_mm, start_rad, sweep_rad } => {
                let steps = ((sweep_rad.abs() * radius_mm * scale as f64).ceil() as usize).clamp(8, 64);
                let pts: Vec<_> = (0..=steps)
                    .map(|i| {
                        let a = start_rad + sweep_rad * (i as f64 / steps as f64);
                        point([center[0] + radius_mm * libm::cos(a), center[1] + radius_mm * libm::sin(a)])
                    })
                    .collect();
                painter.add(egui::Shape::line(pts, line));
            }
        }
    }
    if let Some(family) = crate::fonts::project_family(ui.ctx(), face) {
        for text in labels {
            crate::fonts::paint_placed(&painter, face, family.clone(), &text, point(text.anchor), scale, pen(text.element).color);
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
        align: mcadr_drawing::sheet::Align::Left,
    }
}

fn placeholder_template() -> StandardTemplate {
    let mut formats = BTreeMap::new();
    formats.insert(
        "A4".to_string(),
        FormatSpec { short_mm: 210.0, long_mm: 297.0, default_orientation: Orientation::Portrait, portrait_centers: None, landscape_centers: None },
    );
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
        view_gap_mm: 10.0,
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
        leaders: Default::default(),
        hatch: HatchStyle::default(),
        section_mark: SectionMarkStyle::default(),
        table_pagination: Default::default(),
        pdf: PdfSettings::default(),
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
        let root = std::env::temp_dir().join(format!("mcadr-drawing-settings-{}", std::process::id()));
        let original = library::load("drawing", Some(&root)).one("ESKD").unwrap().element.clone();
        let mut standard = original.clone();
        standard["name"] = json!("СТП");
        standard["strokes_mm"] = json!({ "thick": 0.5, "thin": 0.25 });
        standard["dimensions"] = json!({ "bold": false, "arrow_length_mm": 3.0, "arrow_width_mm": 1.2, "arrow": "outline_triangle" });
        standard["hatch"] = json!({ "angle_deg": 30.0, "step_mm": 3.0, "narrow_fill_mm": 1.5, "text_gap_mm": 0.5 });
        standard["section_mark"] = json!({
            "stroke_length_mm": 12.0, "stroke_width_factor": 1.6, "offset_mm": 3.0,
            "arrow_length_mm": 3.0, "arrow_width_mm": 1.0, "arrow_stem_mm": 4.0, "letter_height_factor": 2.5,
            "alphabet": "ABCDEFGHIJKLMNOPQRSTUVWXYZ", "excluded_letters": "IOQXZ"
        });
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
        let template = mcadr_model::drawing::load_standard("СТП", Some(&root)).unwrap();
        assert_eq!(template.strokes_mm, Strokes { thick: 0.5, thin: 0.2 });
        assert_eq!(
            template.dimensions,
            DimensionStyle { bold: false, arrow_length_mm: 3.0, arrow_width_mm: 1.5, arrow: DimensionArrow::OutlineTriangle, ..Default::default() }
        );
        assert_eq!(template.hatch, HatchStyle { angle_deg: 30.0, step_mm: 3.0, narrow_fill_mm: 1.5, text_gap_mm: 0.5 });
        assert_eq!(
            template.section_mark,
            SectionMarkStyle {
                stroke_length_mm: 12.0,
                stroke_width_factor: 1.6,
                offset_mm: 3.0,
                arrow_length_mm: 3.0,
                arrow_width_mm: 1.0,
                arrow_stem_mm: 4.0,
                letter_height_factor: 2.5,
                alphabet: "ABCDEFGHIJKLMNOPQRSTUVWXYZ".into(),
                excluded_letters: "IOQXZ".into(),
            }
        );
        let mut invalid_hatch = standard.clone();
        invalid_hatch["name"] = json!("bad-hatch");
        invalid_hatch["hatch"]["angle_deg"] = json!(0.0);
        assert!(library::save_drawing_settings(&invalid_hatch, None, Some(&root)).is_err());
        let mut invalid_section_mark = standard.clone();
        invalid_section_mark["name"] = json!("bad-section-mark");
        invalid_section_mark["section_mark"]["stroke_length_mm"] = json!(7.0);
        assert!(library::save_drawing_settings(&invalid_section_mark, None, Some(&root)).is_err());
        let mut invalid_section_offset = standard.clone();
        invalid_section_offset["name"] = json!("bad-section-offset");
        invalid_section_offset["section_mark"]["offset_mm"] = json!(12.0);
        assert!(library::save_drawing_settings(&invalid_section_offset, None, Some(&root)).is_err());
        let mut invalid_section_alphabet = standard.clone();
        invalid_section_alphabet["name"] = json!("bad-section-alphabet");
        invalid_section_alphabet["section_mark"]["alphabet"] = json!("ABCDA");
        assert!(library::save_drawing_settings(&invalid_section_alphabet, None, Some(&root)).is_err());
        let mut invalid_section_excluded = standard.clone();
        invalid_section_excluded["name"] = json!("bad-section-excluded");
        invalid_section_excluded["section_mark"]["excluded_letters"] = json!("QQ");
        assert!(library::save_drawing_settings(&invalid_section_excluded, None, Some(&root)).is_err());
        assert!(template.title_blocks["form1"].cells.iter().any(|cell| cell.text == "Разработал"));
        assert_eq!(std::fs::read_to_string(form_path).unwrap(), form_text);
        let legacy_path = root.join("library/drawing/legacy.json");
        standard["name"] = json!("legacy");
        let dimensions = standard.as_object_mut().unwrap().remove("dimensions").unwrap();
        let section_mark = standard.as_object_mut().unwrap().remove("section_mark").unwrap();
        library::write(&legacy_path, &standard).unwrap();
        let legacy_defaults = mcadr_model::drawing::load_standard("legacy", Some(&root)).unwrap();
        assert_eq!(legacy_defaults.section_mark, SectionMarkStyle::default());
        standard["dimensions"] = dimensions;
        standard["section_mark"] = section_mark;
        let library = library::load("drawing", Some(&root));
        standard["dimensions"]["bold"] = json!(true);
        library::save_drawing_settings(&standard, library.one("legacy").ok(), Some(&root)).unwrap();
        let legacy = mcadr_model::drawing::load_standard("legacy", Some(&root)).unwrap();
        assert_eq!(legacy.strokes_mm, template.strokes_mm);
        assert_eq!(legacy.dimensions, DimensionStyle { bold: true, ..template.dimensions });
        assert_eq!(legacy.section_mark, template.section_mark);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn pdf_sample_controls_colors_and_line_widths_independently() {
        let ctx = egui::Context::default();
        let i18n = I18n::default();
        let layers = BTreeMap::from([("Contour".into(), LayerStyle { color: "#0000ff".into(), width_mm: 0.5, line_type: "solid".into() })]);
        let preview = |monochrome, thin_lines| {
            let pdf = PdfSettings { monochrome, thin_lines, thin_factor: 0.25 };
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| draw_layers_preview(ui, &layers, pdf, &i18n));
            out.textures_delta.clear();
            out.shapes
                .iter()
                .find_map(|s| match s.shape {
                    egui::Shape::LineSegment { stroke, .. } => Some(stroke),
                    _ => None,
                })
                .unwrap()
        };
        let original = preview(false, false);
        assert_eq!(original.color, egui::Color32::BLUE);
        assert!(original.width > 0.);
        let thin = original.width * 0.25;
        assert_eq!(preview(false, true), egui::Stroke::new(thin, egui::Color32::BLUE));
        assert_eq!(preview(true, false), egui::Stroke::new(original.width, egui::Color32::BLACK));
        assert_eq!(preview(true, true), egui::Stroke::new(thin, egui::Color32::BLACK));
    }

    #[test]
    fn counts_section_overrides_and_renders_all_sections_headless() {
        let root = std::env::temp_dir().join(format!("mcadr-drawing-editor-ui-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let eskd = mcadr_model::drawing::load_standard("ESKD", None).unwrap();
        let mut stp = eskd.clone();
        stp.name = "СТП-UI".into();
        stp.strokes_mm.thick = 0.85;
        stp.margins_mm.left = 25.0;
        stp.view_gap_mm = 12.0;
        stp.layers.get_mut("Размеры").unwrap().color = "#0000ff".into();
        stp.layer_assignments.dimension_text = "Текст".into();
        stp.dimensions.decimals = 3;
        stp.dimensions.text_gap_mm = Some(1.25);
        stp.leaders.min_shelf_length_mm = 8.0;
        stp.hatch.angle_deg = 30.0;
        stp.hatch.step_mm = 4.0;
        stp.section_mark.stroke_length_mm = 12.0;
        stp.section_mark.offset_mm = 3.0;
        stp.section_mark.alphabet = "ABCDEFGHIJKLMNOPQRSTUVWXYZ".into();
        stp.section_mark.excluded_letters = "IOQXZ".into();
        stp.table_pagination.max_body_rows = Some(16);
        stp.table_pagination.repeat_header = false;
        stp.pdf.thin_factor = 0.4;
        stp.pdf.monochrome = true;
        let stp_val = edited_standard(&json!(eskd), stp).unwrap();
        library::save_drawing_settings(&stp_val, None, Some(&root)).unwrap();

        let mut settings = DrawingSettings::new_state(Some(&root));
        let stp_idx = settings.library.entries.iter().position(|e| e.name() == "СТП-UI").unwrap();
        settings.select(stp_idx, false);
        assert_eq!(settings.section_overrides_count(DrawingSettingsSection::Layers), 3);
        assert_eq!(settings.section_overrides_count(DrawingSettingsSection::SheetFrame), 2);
        assert_eq!(settings.section_overrides_count(DrawingSettingsSection::Dimensions), 2);
        assert_eq!(settings.section_overrides_count(DrawingSettingsSection::Leaders), 1);
        assert_eq!(settings.section_overrides_count(DrawingSettingsSection::Hatch), 2);
        assert_eq!(settings.section_overrides_count(DrawingSettingsSection::SectionMark), 4);
        assert_eq!(settings.section_overrides_count(DrawingSettingsSection::Tables), 2);
        assert_eq!(settings.section_overrides_count(DrawingSettingsSection::Pdf), 2);
        assert!(settings.draft.pdf.monochrome);
        assert_eq!(settings.draft.pdf.thin_factor, 0.4);
        assert_eq!(settings.draft.pdf.thin_lines, eskd.pdf.thin_lines);
        assert_eq!(settings.draft.dimensions.text_gap_mm, Some(1.25));
        assert_eq!(settings.draft.hatch, HatchStyle { angle_deg: 30.0, step_mm: 4.0, ..eskd.hatch });
        assert_eq!(
            settings.draft.section_mark,
            SectionMarkStyle {
                stroke_length_mm: 12.0,
                offset_mm: 3.0,
                alphabet: "ABCDEFGHIJKLMNOPQRSTUVWXYZ".into(),
                excluded_letters: "IOQXZ".into(),
                ..eskd.section_mark.clone()
            }
        );
        assert_eq!(placeholder_template().hatch, HatchStyle::default());
        assert_eq!(placeholder_template().section_mark, SectionMarkStyle::default());
        assert_eq!(settings.draft.table_pagination.max_body_rows, Some(16));
        assert_eq!(settings.draft.view_gap_mm, 12.0);

        let i18n = I18n::default();
        let ctx = egui::Context::default();
        let mut state = Some(settings);
        let mut render = |sec, only_overridden| {
            let settings = state.as_mut().unwrap();
            settings.section = sec;
            settings.only_overridden = only_overridden;
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    DrawingSettings::show(&mut state, ui, Some(&root), &i18n, &mut BTreeMap::new(), None);
                });
            });
            out.textures_delta.clear();
        };
        for sec in [
            DrawingSettingsSection::ScreenColors,
            DrawingSettingsSection::Standard,
            DrawingSettingsSection::SheetFrame,
            DrawingSettingsSection::TitleBlock,
            DrawingSettingsSection::Layers,
            DrawingSettingsSection::Fonts,
            DrawingSettingsSection::Dimensions,
            DrawingSettingsSection::Leaders,
            DrawingSettingsSection::Hatch,
            DrawingSettingsSection::SectionMark,
            DrawingSettingsSection::TechReq,
            DrawingSettingsSection::Tables,
            DrawingSettingsSection::Pdf,
        ] {
            render(sec, false);
        }
        render(DrawingSettingsSection::Dimensions, true);
        render(DrawingSettingsSection::Leaders, true);
        render(DrawingSettingsSection::Hatch, true);
        render(DrawingSettingsSection::SectionMark, true);
        render(DrawingSettingsSection::Tables, true);
        render(DrawingSettingsSection::Pdf, true);
        std::fs::remove_dir_all(root).unwrap();
    }
}
