//! Universal table and title-block designer shared across standards, BOMs and custom tables (D431).

use datum_drawing::rich_text::{InlineStyle, RichText, TextSpan};
use datum_drawing::sheet::{Align, BorderStyle, CellTemplate, Strokes, TableTemplate};
use datum_table::{Span, Table, layout_merged};
use egui::{Align2, Color32, FontId, Pos2, Rect, Sense, Stroke, StrokeKind, Vec2};

use crate::i18n::I18n;
use crate::rich_text_editor::{RichTextEditorState, show_rich_text_editor};

/// UI state for [`show_table_designer`].
pub struct TableDesignerState {
    pub selected: (usize, usize),
    pub anchor: (usize, usize),
    pub rich_state: RichTextEditorState,
    pub zoom: f32,
}

impl Default for TableDesignerState {
    fn default() -> Self {
        Self { selected: (0, 0), anchor: (0, 0), rich_state: RichTextEditorState::default(), zoom: 3.5 }
    }
}

/// Interactive designer for any [`TableTemplate`] (title blocks, side stamps, BOMs, bend/hole tables).
/// Returns `true` when `table` was modified.
pub fn show_table_designer(ui: &mut egui::Ui, state: &mut TableDesignerState, table: &mut TableTemplate, strokes: Strokes, i18n: &I18n) -> bool {
    let mut changed = false;
    if table.columns_mm.is_empty() {
        table.columns_mm.push(30.0);
    }
    if table.rows_mm.is_empty() {
        table.rows_mm.push(8.0);
    }

    let rows = table.rows_mm.len();
    let cols = table.columns_mm.len();
    state.selected = (state.selected.0.min(rows - 1), state.selected.1.min(cols - 1));
    state.anchor = (state.anchor.0.min(rows - 1), state.anchor.1.min(cols - 1));

    // Resolve active cell origin in case `state.selected` points inside a merged span.
    let active_origin = cell_origin(table, state.selected).unwrap_or(state.selected);
    let r0 = state.selected.0.min(state.anchor.0);
    let r1 = state.selected.0.max(state.anchor.0);
    let c0 = state.selected.1.min(state.anchor.1);
    let c1 = state.selected.1.max(state.anchor.1);

    // 1. Structure toolbar: rows, columns, header_rows, merge/split, sizes.
    ui.horizontal_wrapped(|ui| {
        if ui.button(i18n.t("table-designer-add-row", "+ Row")).clicked() {
            let insert_at = active_origin.0 + 1;
            let h = table.rows_mm[active_origin.0];
            insert_row(table, insert_at, h);
            state.selected.0 = insert_at;
            state.anchor = state.selected;
            changed = true;
        }
        if ui.add_enabled(rows > 1, egui::Button::new(i18n.t("table-designer-del-row", "- Row"))).clicked() {
            remove_row(table, active_origin.0);
            state.selected.0 = active_origin.0.min(table.rows_mm.len() - 1);
            state.anchor = state.selected;
            changed = true;
        }
        if ui.button(i18n.t("table-designer-add-col", "+ Col")).clicked() {
            let insert_at = active_origin.1 + 1;
            let w = table.columns_mm[active_origin.1];
            insert_col(table, insert_at, w);
            state.selected.1 = insert_at;
            state.anchor = state.selected;
            changed = true;
        }
        if ui.add_enabled(cols > 1, egui::Button::new(i18n.t("table-designer-del-col", "- Col"))).clicked() {
            remove_col(table, active_origin.1);
            state.selected.1 = active_origin.1.min(table.columns_mm.len() - 1);
            state.anchor = state.selected;
            changed = true;
        }

        ui.separator();
        ui.label(i18n.t("table-designer-col-width", "Col width, mm"));
        if ui.add(egui::DragValue::new(&mut table.columns_mm[active_origin.1]).range(3.0..=300.0).speed(0.5)).changed() {
            changed = true;
        }
        ui.label(i18n.t("table-designer-row-height", "Row height, mm"));
        if ui.add(egui::DragValue::new(&mut table.rows_mm[active_origin.0]).range(3.0..=100.0).speed(0.5)).changed() {
            changed = true;
        }
        ui.label(i18n.t("table-designer-header-rows", "Header rows"));
        let max_h = table.rows_mm.len();
        if ui.add(egui::DragValue::new(&mut table.header_rows).range(0..=max_h)).changed() {
            changed = true;
        }

        let can_merge = r1 > r0 || c1 > c0;
        if ui.add_enabled(can_merge, egui::Button::new(i18n.t("table-designer-merge", "Merge"))).clicked() {
            merge_range(table, r0, c0, r1 - r0 + 1, c1 - c0 + 1);
            state.selected = (r0, c0);
            state.anchor = (r0, c0);
            changed = true;
        }
        let is_merged = table.cells.iter().any(|c| c.row == active_origin.0 && c.col == active_origin.1 && (c.row_span > 1 || c.col_span > 1));
        if ui.add_enabled(is_merged, egui::Button::new(i18n.t("table-designer-split", "Split"))).clicked()
            && let Some(cell) = table.cells.iter_mut().find(|c| c.row == active_origin.0 && c.col == active_origin.1)
        {
            cell.row_span = 1;
            cell.col_span = 1;
            changed = true;
        }
        ui.label(i18n.t("table-designer-zoom", "Zoom"));
        ui.add(egui::DragValue::new(&mut state.zoom).range(1.5..=8.0).speed(0.1));
    });

    // 2. Interactive table grid canvas.
    let mut dt = Table::new(table.columns_mm.clone(), table.rows_mm.len());
    for (r, &h) in table.rows_mm.iter().enumerate() {
        dt.set_height(r, h);
    }
    let spans: Vec<Span> = table.cells.iter().map(|c| Span { row: c.row, col: c.col, row_span: c.row_span, col_span: c.col_span }).collect();
    let grid = layout_merged(&dt, &spans);
    let [tw, th] = grid.size();
    let zoom = state.zoom;

    egui::ScrollArea::both().max_height(260.0).id_salt("table-designer-grid").show(ui, |ui| {
        let size = Vec2::new((tw as f32 * zoom).max(40.0), (th as f32 * zoom).max(30.0));
        let (rect, response) = ui.allocate_exact_size(size, Sense::click());
        let painter = ui.painter_at(rect);
        let to_screen = |p: [f64; 2]| Pos2::new(rect.min.x + p[0] as f32 * zoom, rect.min.y + p[1] as f32 * zoom);

        painter.rect_filled(rect, 0.0, Color32::from_rgb(252, 252, 250));

        // Highlight header rows.
        if table.header_rows > 0 && table.header_rows < grid.ys.len() {
            let hy1 = to_screen([0.0, grid.ys[table.header_rows]]).y;
            let hrect = Rect::from_min_max(rect.min, Pos2::new(rect.max.x, hy1));
            painter.rect_filled(hrect, 0.0, Color32::from_rgba_unmultiplied(70, 130, 210, 28));
        }

        // Highlight selected range & active cell.
        let sel_rect = Rect::from_min_max(to_screen([grid.xs[c0], grid.ys[r0]]), to_screen([grid.xs[c1 + 1], grid.ys[r1 + 1]]));
        painter.rect_filled(sel_rect, 0.0, Color32::from_rgba_unmultiplied(60, 140, 230, 40));

        if let Some(cell) = table.cells.iter().find(|c| c.row == active_origin.0 && c.col == active_origin.1)
            && let Some(cr) = grid.span(Span { row: cell.row, col: cell.col, row_span: cell.row_span, col_span: cell.col_span })
        {
            let srect = Rect::from_min_max(to_screen([cr.x, cr.y]), to_screen([cr.x + cr.w, cr.y + cr.h]));
            painter.rect_stroke(srect, 0.0, Stroke::new(2.0, Color32::from_rgb(30, 110, 220)), StrokeKind::Inside);
        }

        // Draw cell borders respecting style-driven `CellBorders` and `thin_h` / `thin_v`.
        let rows_n = table.rows_mm.len();
        let cols_n = table.columns_mm.len();
        let owner = build_owner(table, rows_n, cols_n);
        let thin_px = (strokes.thin as f32 * zoom * 0.45).max(1.0);
        let thick_px = (strokes.thick as f32 * zoom * 0.45).max(1.8);
        let line_color = Color32::from_rgb(25, 25, 25);
        let hidden_color = Color32::from_rgba_unmultiplied(150, 150, 150, 70);

        for (r, &y) in grid.ys.iter().enumerate() {
            for c in 0..cols_n {
                if r > 0 && r < rows_n && owner[(r - 1) * cols_n + c].is_some() && owner[(r - 1) * cols_n + c] == owner[r * cols_n + c] {
                    continue;
                }
                let default_style = if table.thin_h.iter().any(|rule| rule.row == r && c >= rule.col_start && c < rule.col_end) {
                    BorderStyle::Thin
                } else {
                    BorderStyle::Thick
                };
                let above = (r > 0).then(|| owner[(r - 1) * cols_n + c]).flatten().and_then(|idx| {
                    let cell = &table.cells[idx];
                    (cell.row + cell.row_span == r).then(|| cell.borders.as_ref().and_then(|b| b.bottom)).flatten()
                });
                let below = (r < rows_n).then(|| owner[r * cols_n + c]).flatten().and_then(|idx| {
                    let cell = &table.cells[idx];
                    (cell.row == r).then(|| cell.borders.as_ref().and_then(|b| b.top)).flatten()
                });
                let style = resolve_edge(above, below, default_style);
                let stroke = match style {
                    BorderStyle::None => Stroke::new(0.8, hidden_color),
                    BorderStyle::Thin => Stroke::new(thin_px, line_color),
                    BorderStyle::Thick => Stroke::new(thick_px, line_color),
                };
                painter.line_segment([to_screen([grid.xs[c], y]), to_screen([grid.xs[c + 1], y])], stroke);
            }
        }

        for (c, &x) in grid.xs.iter().enumerate() {
            for r in 0..rows_n {
                if c > 0 && c < cols_n && owner[r * cols_n + c - 1].is_some() && owner[r * cols_n + c - 1] == owner[r * cols_n + c] {
                    continue;
                }
                let default_style = if table.thin_v.iter().any(|rule| rule.col == c && r >= rule.row_start && r < rule.row_end) {
                    BorderStyle::Thin
                } else {
                    BorderStyle::Thick
                };
                let left = (c > 0).then(|| owner[r * cols_n + c - 1]).flatten().and_then(|idx| {
                    let cell = &table.cells[idx];
                    (cell.col + cell.col_span == c).then(|| cell.borders.as_ref().and_then(|b| b.right)).flatten()
                });
                let right = (c < cols_n).then(|| owner[r * cols_n + c]).flatten().and_then(|idx| {
                    let cell = &table.cells[idx];
                    (cell.col == c).then(|| cell.borders.as_ref().and_then(|b| b.left)).flatten()
                });
                let style = resolve_edge(left, right, default_style);
                let stroke = match style {
                    BorderStyle::None => Stroke::new(0.8, hidden_color),
                    BorderStyle::Thin => Stroke::new(thin_px, line_color),
                    BorderStyle::Thick => Stroke::new(thick_px, line_color),
                };
                painter.line_segment([to_screen([x, grid.ys[r]]), to_screen([x, grid.ys[r + 1]])], stroke);
            }
        }

        // Draw cell preview text.
        for cell in &table.cells {
            let Some(cr) = grid.span(Span { row: cell.row, col: cell.col, row_span: cell.row_span, col_span: cell.col_span }) else {
                continue;
            };
            let label = cell_preview(cell);
            if label.is_empty() {
                continue;
            }
            let font_px = (cell.height_mm.unwrap_or(3.5) as f32 * zoom * 0.9).clamp(8.0, 24.0);
            let srect = Rect::from_min_max(to_screen([cr.x, cr.y]), to_screen([cr.x + cr.w, cr.y + cr.h]));
            if cell.angle_deg != 0.0 {
                let galley = painter.layout_no_wrap(label, FontId::proportional(font_px), Color32::from_rgb(20, 20, 20));
                let angle_rad = -(cell.angle_deg as f32).to_radians();
                let (sin, cos) = (angle_rad.sin(), angle_rad.cos());
                let half = galley.size() * 0.5;
                let rotated_half = Vec2::new(half.x * cos - half.y * sin, half.x * sin + half.y * cos);
                let mut shape = egui::epaint::TextShape::new(srect.center() - rotated_half, galley, Color32::from_rgb(20, 20, 20));
                shape.angle = angle_rad;
                painter.add(shape);
            } else {
                let (pos, align) = match cell.align {
                    Align::Left => (Pos2::new(srect.min.x + 4.0, srect.center().y), Align2::LEFT_CENTER),
                    Align::Center => (srect.center(), Align2::CENTER_CENTER),
                    Align::Right => (Pos2::new(srect.max.x - 4.0, srect.center().y), Align2::RIGHT_CENTER),
                };
                painter.text(pos, align, label, FontId::proportional(font_px), Color32::from_rgb(20, 20, 20));
            }
        }

        if response.clicked()
            && let Some(pos) = response.interact_pointer_pos()
        {
            let local = [((pos.x - rect.min.x) / zoom) as f64, ((pos.y - rect.min.y) / zoom) as f64];
            if let Some(hit) = grid.at(local) {
                let shift = ui.input(|i| i.modifiers.shift);
                state.selected = hit;
                if !shift {
                    state.anchor = hit;
                }
                state.rich_state.line = 0;
                state.rich_state.span = 0;
            }
        }
    });

    // 3. Selected cell properties & rich-text editor.
    ui.separator();
    let cell_idx = ensure_cell(table, active_origin);
    let cell = &mut table.cells[cell_idx];

    ui.horizontal_wrapped(|ui| {
        ui.label(format!("{}: ({}, {})", i18n.t("table-designer-cell", "Cell"), cell.row + 1, cell.col + 1));
        if ui.selectable_value(&mut cell.align, Align::Left, i18n.t("table-designer-align-left", "Left")).changed() {
            changed = true;
        }
        if ui.selectable_value(&mut cell.align, Align::Center, i18n.t("table-designer-align-center", "Center")).changed() {
            changed = true;
        }
        if ui.selectable_value(&mut cell.align, Align::Right, i18n.t("table-designer-align-right", "Right")).changed() {
            changed = true;
        }

        ui.label(i18n.t("table-designer-cell-height", "Text h"));
        let h_label = cell.height_mm.map_or_else(|| i18n.t("rich-text-inherit", "Default").to_string(), |h| format!("{h}"));
        egui::ComboBox::from_id_salt(("td-cell-h", cell.row, cell.col)).selected_text(h_label).show_ui(ui, |ui| {
            if ui.selectable_value(&mut cell.height_mm, None, i18n.t("rich-text-inherit", "Default")).changed() {
                changed = true;
            }
            for h in [2.5, 3.5, 5.0, 7.0] {
                if ui.selectable_value(&mut cell.height_mm, Some(h), format!("{h}")).changed() {
                    changed = true;
                }
            }
        });

        let mut bold = cell.bold.unwrap_or(false);
        if ui.checkbox(&mut bold, i18n.t("rich-text-bold", "Bold")).changed() {
            cell.bold = Some(bold);
            changed = true;
        }

        ui.separator();
        ui.label(i18n.t("table-designer-rotation", "Rotation"));
        for deg in [0.0, 90.0, 180.0, 270.0] {
            let active = (cell.angle_deg - deg).abs() < 0.5;
            if ui.selectable_label(active, format!("{deg:.0}°")).clicked() {
                cell.angle_deg = deg;
                changed = true;
            }
        }
    });

    ui.horizontal_wrapped(|ui| {
        let mut custom_wf = cell.width_factor.is_some();
        if ui.checkbox(&mut custom_wf, i18n.t("table-designer-width-factor", "Width factor")).changed() {
            cell.width_factor = if custom_wf { Some(0.8) } else { None };
            changed = true;
        }
        if let Some(wf) = &mut cell.width_factor
            && ui.add(egui::DragValue::new(wf).range(0.4..=1.5).speed(0.05).fixed_decimals(2)).changed()
        {
            changed = true;
        }

        let mut custom_min_wf = cell.min_width_factor.is_some();
        if ui.checkbox(&mut custom_min_wf, i18n.t("table-designer-min-width-factor", "Min auto compression")).changed() {
            cell.min_width_factor = if custom_min_wf { Some(0.65) } else { None };
            changed = true;
        }
        if let Some(min_wf) = &mut cell.min_width_factor
            && ui.add(egui::DragValue::new(min_wf).range(0.4..=1.0).speed(0.05).fixed_decimals(2)).changed()
        {
            changed = true;
        }
    });

    // Style-driven cell borders (Top / Bottom / Left / Right).
    ui.horizontal_wrapped(|ui| {
        ui.label(i18n.t("table-designer-borders", "Borders"));
        let mut borders = cell.borders.unwrap_or_default();
        let mut border_changed = false;
        border_changed |= border_combo(ui, ("td-b-top", cell.row, cell.col), i18n.t("table-designer-border-top", "Top"), &mut borders.top, i18n);
        border_changed |=
            border_combo(ui, ("td-b-bot", cell.row, cell.col), i18n.t("table-designer-border-bottom", "Bottom"), &mut borders.bottom, i18n);
        border_changed |= border_combo(ui, ("td-b-left", cell.row, cell.col), i18n.t("table-designer-border-left", "Left"), &mut borders.left, i18n);
        border_changed |=
            border_combo(ui, ("td-b-right", cell.row, cell.col), i18n.t("table-designer-border-right", "Right"), &mut borders.right, i18n);
        if border_changed {
            cell.borders = if borders.is_empty() { None } else { Some(borders) };
            changed = true;
        }
    });

    if cell.rich.is_none() {
        cell.rich = Some(RichText::from_legacy_text(&cell.text));
    }
    if let Some(rich) = &mut cell.rich
        && show_rich_text_editor(ui, &mut state.rich_state, rich, i18n)
    {
        cell.text = rich_to_plain(rich);
        changed = true;
    }

    changed
}

fn border_combo(ui: &mut egui::Ui, id: (&str, usize, usize), label: &str, value: &mut Option<BorderStyle>, i18n: &I18n) -> bool {
    let mut changed = false;
    let text = match *value {
        None => i18n.t("table-designer-border-default", "Auto"),
        Some(BorderStyle::None) => i18n.t("table-designer-border-none", "None"),
        Some(BorderStyle::Thin) => i18n.t("table-designer-border-thin", "Thin"),
        Some(BorderStyle::Thick) => i18n.t("table-designer-border-thick", "Thick"),
    };
    ui.label(label);
    egui::ComboBox::from_id_salt(id).selected_text(text).width(80.0).show_ui(ui, |ui| {
        changed |= ui.selectable_value(value, None, i18n.t("table-designer-border-default", "Auto")).changed();
        changed |= ui.selectable_value(value, Some(BorderStyle::None), i18n.t("table-designer-border-none", "None")).changed();
        changed |= ui.selectable_value(value, Some(BorderStyle::Thin), i18n.t("table-designer-border-thin", "Thin")).changed();
        changed |= ui.selectable_value(value, Some(BorderStyle::Thick), i18n.t("table-designer-border-thick", "Thick")).changed();
    });
    changed
}

fn resolve_edge(a: Option<BorderStyle>, b: Option<BorderStyle>, default_style: BorderStyle) -> BorderStyle {
    match (a, b) {
        (Some(x), Some(y)) => x.max(y),
        (Some(x), None) | (None, Some(x)) => x,
        (None, None) => default_style,
    }
}

fn build_owner(table: &TableTemplate, rows: usize, cols: usize) -> Vec<Option<usize>> {
    let mut owner = vec![None; rows * cols];
    for (idx, cell) in table.cells.iter().enumerate() {
        let r_end = cell.row.saturating_add(cell.row_span).min(rows);
        let c_end = cell.col.saturating_add(cell.col_span).min(cols);
        for r in cell.row..r_end {
            for c in cell.col..c_end {
                owner[r * cols + c] = Some(idx);
            }
        }
    }
    owner
}

fn cell_origin(table: &TableTemplate, at: (usize, usize)) -> Option<(usize, usize)> {
    table.cells.iter().find(|c| at.0 >= c.row && at.0 < c.row + c.row_span && at.1 >= c.col && at.1 < c.col + c.col_span).map(|c| (c.row, c.col))
}

fn ensure_cell(table: &mut TableTemplate, at: (usize, usize)) -> usize {
    if let Some(idx) = table.cells.iter().position(|c| c.row == at.0 && c.col == at.1) {
        return idx;
    }
    table.cells.push(CellTemplate {
        row: at.0,
        col: at.1,
        row_span: 1,
        col_span: 1,
        text: String::new(),
        rich: None,
        borders: None,
        height_mm: None,
        slant: None,
        bold: None,
        width_factor: None,
        min_width_factor: None,
        align: Align::Left,
        angle_deg: 0.0,
    });
    table.cells.len() - 1
}

fn merge_range(table: &mut TableTemplate, row: usize, col: usize, row_span: usize, col_span: usize) {
    let mut first_text = String::new();
    let mut first_rich = None;
    for cell in &table.cells {
        if cell.row >= row && cell.row < row + row_span && cell.col >= col && cell.col < col + col_span {
            if first_rich.is_none() && cell.rich.as_ref().is_some_and(|r| !r.is_empty()) {
                first_rich = cell.rich.clone();
            }
            if first_text.is_empty() && !cell.text.is_empty() {
                first_text = cell.text.clone();
            }
        }
    }
    table.cells.retain(|c| !(c.row >= row && c.row < row + row_span && c.col >= col && c.col < col + col_span));
    table.cells.push(CellTemplate {
        row,
        col,
        row_span,
        col_span,
        text: first_text,
        rich: first_rich,
        borders: None,
        height_mm: None,
        slant: None,
        bold: None,
        width_factor: None,
        min_width_factor: None,
        align: Align::Center,
        angle_deg: 0.0,
    });
}

fn insert_row(table: &mut TableTemplate, at: usize, height_mm: f64) {
    table.rows_mm.insert(at, height_mm);
    if table.header_rows >= at && at > 0 {
        table.header_rows += 1;
    }
    for cell in &mut table.cells {
        if cell.row >= at {
            cell.row += 1;
        } else if cell.row + cell.row_span > at {
            cell.row_span += 1;
        }
    }
    for rule in &mut table.thin_h {
        if rule.row >= at {
            rule.row += 1;
        }
    }
    for rule in &mut table.thin_v {
        if rule.row_start >= at {
            rule.row_start += 1;
        }
        if rule.row_end >= at {
            rule.row_end += 1;
        }
    }
}

fn remove_row(table: &mut TableTemplate, at: usize) {
    table.rows_mm.remove(at);
    table.header_rows = table.header_rows.min(table.rows_mm.len());
    table.cells.retain_mut(|cell| {
        if cell.row == at && cell.row_span == 1 {
            return false;
        }
        if cell.row > at {
            cell.row -= 1;
        } else if cell.row + cell.row_span > at {
            cell.row_span -= 1;
        }
        cell.row_span > 0
    });
    table.thin_h.retain_mut(|rule| {
        if rule.row == at {
            return false;
        }
        if rule.row > at {
            rule.row -= 1;
        }
        true
    });
    table.thin_v.retain_mut(|rule| {
        if rule.row_start > at {
            rule.row_start -= 1;
        }
        if rule.row_end > at {
            rule.row_end -= 1;
        }
        rule.row_start < rule.row_end
    });
}

fn insert_col(table: &mut TableTemplate, at: usize, width_mm: f64) {
    table.columns_mm.insert(at, width_mm);
    for cell in &mut table.cells {
        if cell.col >= at {
            cell.col += 1;
        } else if cell.col + cell.col_span > at {
            cell.col_span += 1;
        }
    }
    for rule in &mut table.thin_v {
        if rule.col >= at {
            rule.col += 1;
        }
    }
    for rule in &mut table.thin_h {
        if rule.col_start >= at {
            rule.col_start += 1;
        }
        if rule.col_end >= at {
            rule.col_end += 1;
        }
    }
}

fn remove_col(table: &mut TableTemplate, at: usize) {
    table.columns_mm.remove(at);
    table.cells.retain_mut(|cell| {
        if cell.col == at && cell.col_span == 1 {
            return false;
        }
        if cell.col > at {
            cell.col -= 1;
        } else if cell.col + cell.col_span > at {
            cell.col_span -= 1;
        }
        cell.col_span > 0
    });
    table.thin_v.retain_mut(|rule| {
        if rule.col == at {
            return false;
        }
        if rule.col > at {
            rule.col -= 1;
        }
        true
    });
    table.thin_h.retain_mut(|rule| {
        if rule.col_start > at {
            rule.col_start -= 1;
        }
        if rule.col_end > at {
            rule.col_end -= 1;
        }
        rule.col_start < rule.col_end
    });
}

fn cell_preview(cell: &CellTemplate) -> String {
    if let Some(rich) = &cell.rich {
        let s = rich_to_plain(rich);
        if !s.is_empty() {
            return s;
        }
    }
    cell.text.clone()
}

fn rich_to_plain(rich: &RichText) -> String {
    rich.lines
        .iter()
        .map(|line| {
            line.iter()
                .map(|span| match span {
                    TextSpan::Text { text, .. } => text.clone(),
                    TextSpan::Field { key, .. } => format!("{{{key}}}"),
                    TextSpan::Fraction { over, under, bar: true, .. } => format!("[{over} | {under}]"),
                    TextSpan::Fraction { over, under, bar: false, .. } => format!("({over}/{under})"),
                    TextSpan::Subscript { text, .. } => format!("_{text}"),
                    TextSpan::Superscript { text, .. } => format!("^{text}"),
                })
                .collect::<Vec<_>>()
                .join("")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[allow(dead_code)]
fn _unused_inline(_: InlineStyle) {}
