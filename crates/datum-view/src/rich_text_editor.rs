//! Shared UI editor for rich text, special symbols, dynamic document/part fields and text blocks.

use datum_drawing::font::Slant;
use datum_drawing::rich_text::{InlineStyle, ParagraphListKind, RichText, SPECIAL_SYMBOLS, TextBlock, TextParagraph, TextSpan};

use crate::i18n::I18n;

/// Available dynamic document and part fields for insertion into text blocks and tables.
pub const DRAWING_FIELDS: &[(&str, &str)] = &[
    ("title", "Наименование"),
    ("designation", "Обозначение"),
    ("material", "Материал"),
    ("mass", "Масса"),
    ("sheet.thickness", "Толщина листа"),
    ("roles.developer", "Разработал"),
    ("roles.checker", "Проверил"),
    ("sheet", "Лист"),
    ("sheets", "Листов"),
];

const SYMBOL_CATEGORIES: &[&str] = &["Все", "Размеры", "Допуски формы", "Математика", "Греческие", "Прочие"];
const FONT_HEIGHTS_MM: &[f64] = &[2.5, 3.5, 5.0, 7.0];

/// UI selection state for [`show_rich_text_editor`].
#[derive(Default)]
pub struct RichTextEditorState {
    pub line: usize,
    pub span: usize,
    pub symbol_category: usize,
}

/// Shared rich-text editor widget used by both the text-block editor and the table designer.
/// Returns `true` when `rich` was modified.
pub fn show_rich_text_editor(ui: &mut egui::Ui, state: &mut RichTextEditorState, rich: &mut RichText, i18n: &I18n) -> bool {
    let mut changed = false;
    if rich.lines.is_empty() {
        rich.lines.push(vec![TextSpan::Text { text: String::new(), style: InlineStyle::default() }]);
    }
    state.line = state.line.min(rich.lines.len().saturating_sub(1));
    if rich.lines[state.line].is_empty() {
        rich.lines[state.line].push(TextSpan::Text { text: String::new(), style: InlineStyle::default() });
    }
    state.span = state.span.min(rich.lines[state.line].len().saturating_sub(1));

    // Line & span pills.
    ui.horizontal_wrapped(|ui| {
        ui.label(i18n.t("rich-text-fragments", "Fragments"));
        for (li, line) in rich.lines.iter().enumerate() {
            if li > 0 {
                ui.label("↵");
            }
            for (si, span) in line.iter().enumerate() {
                let selected = li == state.line && si == state.span;
                let preview = span_preview(span);
                if ui.selectable_label(selected, preview).clicked() {
                    state.line = li;
                    state.span = si;
                }
            }
        }
    });

    // Add / remove span buttons.
    ui.horizontal_wrapped(|ui| {
        if ui.button(i18n.t("rich-text-add-text", "+ Text")).clicked() {
            rich.lines[state.line].push(TextSpan::Text { text: String::new(), style: InlineStyle::default() });
            state.span = rich.lines[state.line].len() - 1;
            changed = true;
        }
        if ui.button(i18n.t("rich-text-add-fraction", "+ Fraction")).clicked() {
            rich.lines[state.line].push(TextSpan::Fraction { over: String::new(), under: String::new(), bar: true, style: InlineStyle::default() });
            state.span = rich.lines[state.line].len() - 1;
            changed = true;
        }
        if ui.button(i18n.t("rich-text-add-tolerance", "+ Tolerance")).clicked() {
            rich.lines[state.line].push(TextSpan::Fraction { over: "+0,1".into(), under: "-0,1".into(), bar: false, style: InlineStyle::default() });
            state.span = rich.lines[state.line].len() - 1;
            changed = true;
        }
        if ui.button(i18n.t("rich-text-add-sup", "+ Sup")).clicked() {
            rich.lines[state.line].push(TextSpan::Superscript { text: String::new(), style: InlineStyle::default() });
            state.span = rich.lines[state.line].len() - 1;
            changed = true;
        }
        if ui.button(i18n.t("rich-text-add-sub", "+ Sub")).clicked() {
            rich.lines[state.line].push(TextSpan::Subscript { text: String::new(), style: InlineStyle::default() });
            state.span = rich.lines[state.line].len() - 1;
            changed = true;
        }
        if ui.button(i18n.t("rich-text-new-line", "+ New line")).clicked() {
            rich.lines.insert(state.line + 1, vec![TextSpan::Text { text: String::new(), style: InlineStyle::default() }]);
            state.line += 1;
            state.span = 0;
            changed = true;
        }
        let can_remove = rich.lines.len() > 1 || rich.lines[state.line].len() > 1;
        if ui.add_enabled(can_remove, egui::Button::new(i18n.t("rich-text-remove", "Remove"))).clicked() {
            rich.lines[state.line].remove(state.span);
            if rich.lines[state.line].is_empty() && rich.lines.len() > 1 {
                rich.lines.remove(state.line);
                state.line = state.line.min(rich.lines.len() - 1);
            }
            state.span = state.span.min(rich.lines[state.line].len().saturating_sub(1));
            changed = true;
        }
    });

    // Active span content & inline style.
    let active = &mut rich.lines[state.line][state.span];
    match active {
        TextSpan::Text { text, .. } | TextSpan::Subscript { text, .. } | TextSpan::Superscript { text, .. } => {
            ui.horizontal(|ui| {
                ui.label(i18n.t("rich-text-content", "Text"));
                if ui.add(egui::TextEdit::singleline(text).desired_width(240.0)).changed() {
                    changed = true;
                }
            });
        }
        TextSpan::Fraction { over, under, bar, .. } => {
            ui.horizontal(|ui| {
                ui.label(i18n.t("rich-text-over", "Upper"));
                if ui.add(egui::TextEdit::singleline(over).desired_width(110.0)).changed() {
                    changed = true;
                }
                ui.label(i18n.t("rich-text-under", "Lower"));
                if ui.add(egui::TextEdit::singleline(under).desired_width(110.0)).changed() {
                    changed = true;
                }
                if ui.checkbox(bar, i18n.t("rich-text-bar", "Bar")).changed() {
                    changed = true;
                }
            });
        }
        TextSpan::Field { key, .. } => {
            ui.horizontal(|ui| {
                ui.label(i18n.t("rich-text-field", "Field"));
                let current_label = DRAWING_FIELDS.iter().find(|(k, _)| k == key).map_or(key.as_str(), |(_, label)| *label);
                egui::ComboBox::from_id_salt(("rich-field-key", state.line, state.span)).selected_text(current_label).show_ui(ui, |ui| {
                    for &(field_key, field_label) in DRAWING_FIELDS {
                        if ui.selectable_value(key, field_key.to_string(), format!("{field_label} {{{field_key}}}")).changed() {
                            changed = true;
                        }
                    }
                });
            });
        }
    }

    let style = span_style_mut(active);
    ui.horizontal(|ui| {
        ui.label(i18n.t("rich-text-height", "Height, mm"));
        let height_label = style.height_mm.map_or_else(|| i18n.t("rich-text-inherit", "Default").to_string(), |h| format!("{h}"));
        egui::ComboBox::from_id_salt(("rich-span-height", state.line, state.span)).selected_text(height_label).show_ui(ui, |ui| {
            if ui.selectable_value(&mut style.height_mm, None, i18n.t("rich-text-inherit", "Default")).changed() {
                changed = true;
            }
            for &h in FONT_HEIGHTS_MM {
                if ui.selectable_value(&mut style.height_mm, Some(h), format!("{h}")).changed() {
                    changed = true;
                }
            }
        });
        let mut bold = style.bold.unwrap_or(false);
        if ui.checkbox(&mut bold, i18n.t("rich-text-bold", "Bold")).changed() {
            style.bold = Some(bold);
            changed = true;
        }
        let mut slanted = style.slant == Some(Slant::Slanted);
        if ui.checkbox(&mut slanted, i18n.t("rich-text-slanted", "Slanted")).changed() {
            style.slant = Some(if slanted { Slant::Slanted } else { Slant::Regular });
            changed = true;
        }
        let mut custom_wf = style.width_factor.is_some();
        if ui.checkbox(&mut custom_wf, i18n.t("rich-text-width-factor", "Compression")).changed() {
            style.width_factor = if custom_wf { Some(0.8) } else { None };
            changed = true;
        }
        if let Some(wf) = &mut style.width_factor
            && ui.add(egui::DragValue::new(wf).range(0.4..=1.5).speed(0.05).fixed_decimals(2)).changed()
        {
            changed = true;
        }
    });

    // Special symbols + dynamic fields side by side.
    ui.separator();
    ui.horizontal_wrapped(|ui| {
        ui.label(i18n.t("rich-text-symbols", "Symbols"));
        for (idx, &cat) in SYMBOL_CATEGORIES.iter().enumerate() {
            if ui.selectable_label(state.symbol_category == idx, cat).clicked() {
                state.symbol_category = idx;
            }
        }
    });
    let active_category = SYMBOL_CATEGORIES.get(state.symbol_category).copied().unwrap_or("Все");
    ui.horizontal_wrapped(|ui| {
        for entry in SPECIAL_SYMBOLS {
            if active_category != "Все" && entry.category != active_category {
                continue;
            }
            if ui.button(entry.symbol).on_hover_text(entry.name).clicked() {
                insert_symbol(&mut rich.lines[state.line], &mut state.span, entry.symbol);
                changed = true;
            }
        }
    });

    ui.horizontal_wrapped(|ui| {
        ui.label(i18n.t("rich-text-fields", "Insert field"));
        for &(field_key, field_label) in DRAWING_FIELDS {
            if ui.small_button(field_label).on_hover_text(format!("{{{field_key}}}")).clicked() {
                rich.lines[state.line].push(TextSpan::Field { key: field_key.to_string(), style: InlineStyle::default() });
                state.span = rich.lines[state.line].len() - 1;
                changed = true;
            }
        }
    });

    changed
}

/// UI selection state for [`show_text_block_editor`].
#[derive(Default)]
pub struct TextBlockEditorState {
    pub selected: usize,
    pub rich_state: RichTextEditorState,
}

/// Multi-paragraph text editor (technical requirements, notes) built on top of [`show_rich_text_editor`].
pub fn show_text_block_editor(ui: &mut egui::Ui, state: &mut TextBlockEditorState, block: &mut TextBlock, i18n: &I18n) -> bool {
    let mut changed = false;
    if block.paragraphs.is_empty() {
        block.paragraphs.push(TextParagraph::default());
    }
    state.selected = state.selected.min(block.paragraphs.len() - 1);

    ui.horizontal(|ui| {
        ui.label(i18n.t("text-block-width", "Column width, mm"));
        if ui.add(egui::DragValue::new(&mut block.column_width_mm).range(20.0..=400.0).speed(1.0)).changed() {
            changed = true;
        }
        if ui.button(i18n.t("text-block-add-paragraph", "+ Paragraph")).clicked() {
            block.paragraphs.push(TextParagraph { list: block.paragraphs[state.selected].list, ..TextParagraph::default() });
            state.selected = block.paragraphs.len() - 1;
            state.rich_state.line = 0;
            state.rich_state.span = 0;
            changed = true;
        }
        let can_del = block.paragraphs.len() > 1;
        if ui.add_enabled(can_del, egui::Button::new(i18n.t("text-block-del-paragraph", "Delete paragraph"))).clicked() {
            block.paragraphs.remove(state.selected);
            state.selected = state.selected.min(block.paragraphs.len() - 1);
            changed = true;
        }
        if ui.add_enabled(state.selected > 0, egui::Button::new("↑")).clicked() {
            block.paragraphs.swap(state.selected, state.selected - 1);
            state.selected -= 1;
            changed = true;
        }
        if ui.add_enabled(state.selected + 1 < block.paragraphs.len(), egui::Button::new("↓")).clicked() {
            block.paragraphs.swap(state.selected, state.selected + 1);
            state.selected += 1;
            changed = true;
        }
    });

    let mut number = 0usize;
    for (idx, para) in block.paragraphs.iter().enumerate() {
        let prefix = match para.list {
            ParagraphListKind::Plain => {
                number = 0;
                String::new()
            }
            ParagraphListKind::Numbered => {
                number += 1;
                format!("{number}. ")
            }
            ParagraphListKind::Bulleted => {
                number = 0;
                "• ".to_string()
            }
        };
        let label = format!("{prefix}{}", rich_preview(&para.rich));
        if ui.selectable_label(idx == state.selected, label).clicked() {
            state.selected = idx;
            state.rich_state.line = 0;
            state.rich_state.span = 0;
        }
    }

    ui.separator();
    let para = &mut block.paragraphs[state.selected];
    ui.horizontal(|ui| {
        ui.label(i18n.t("text-block-list", "List"));
        if ui.selectable_value(&mut para.list, ParagraphListKind::Plain, i18n.t("text-block-list-plain", "Plain")).changed() {
            changed = true;
        }
        if ui.selectable_value(&mut para.list, ParagraphListKind::Numbered, i18n.t("text-block-list-numbered", "Numbered")).changed() {
            changed = true;
        }
        if ui.selectable_value(&mut para.list, ParagraphListKind::Bulleted, i18n.t("text-block-list-bulleted", "Bulleted")).changed() {
            changed = true;
        }
        ui.label(i18n.t("text-block-indent", "Indent, mm"));
        if ui.add(egui::DragValue::new(&mut para.indent_mm).range(0.0..=50.0).speed(0.5)).changed() {
            changed = true;
        }
    });

    if show_rich_text_editor(ui, &mut state.rich_state, &mut para.rich, i18n) {
        changed = true;
    }

    changed
}

fn span_style_mut(span: &mut TextSpan) -> &mut InlineStyle {
    match span {
        TextSpan::Text { style, .. }
        | TextSpan::Field { style, .. }
        | TextSpan::Fraction { style, .. }
        | TextSpan::Subscript { style, .. }
        | TextSpan::Superscript { style, .. } => style,
    }
}

fn insert_symbol(line: &mut Vec<TextSpan>, span_idx: &mut usize, symbol: &str) {
    match line.get_mut(*span_idx) {
        Some(TextSpan::Text { text, .. } | TextSpan::Subscript { text, .. } | TextSpan::Superscript { text, .. }) => {
            text.push_str(symbol);
        }
        Some(TextSpan::Fraction { over, .. }) => {
            over.push_str(symbol);
        }
        _ => {
            line.push(TextSpan::Text { text: symbol.to_string(), style: InlineStyle::default() });
            *span_idx = line.len() - 1;
        }
    }
}

fn span_preview(span: &TextSpan) -> String {
    match span {
        TextSpan::Text { text, .. } if text.is_empty() => "[…]".into(),
        TextSpan::Text { text, .. } => text.clone(),
        TextSpan::Field { key, .. } => format!("{{{key}}}"),
        TextSpan::Fraction { over, under, bar: true, .. } => format!("[{over}|{under}]"),
        TextSpan::Fraction { over, under, bar: false, .. } => format!("({over}/{under})"),
        TextSpan::Subscript { text, .. } => format!("_{text}"),
        TextSpan::Superscript { text, .. } => format!("^{text}"),
    }
}

fn rich_preview(rich: &RichText) -> String {
    let joined: String = rich.lines.iter().flat_map(|l| l.iter().map(span_preview)).collect::<Vec<_>>().join("");
    if joined.trim().is_empty() { "<пустой абзац>".into() } else { joined }
}
