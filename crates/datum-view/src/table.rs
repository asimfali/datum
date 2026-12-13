//! The table editor (D178): a window of its own showing a `datum_table::Table` as a grid,
//! edited as in a spreadsheet, and the first table it is bound to: the model's parameters.
//! The editor only reports what was edited and which rows to delete; what that does to the
//! model is the source's mapping to requests below.

use std::collections::BTreeMap;

use datum_table::{Line, Piece, Slot, Table, layout, parse_tsv, pieces, place, text_of};
use egui::{Align2, Button, Color32, Event, FontId, Key, KeyboardShortcut, Modifiers, Pos2, Rect, Sense, Stroke, StrokeKind, TextStyle, Vec2};
use serde_json::{Value as Json, json};

use crate::actions::{ACTIONS, Act, Context, Keys};
use crate::app::{Request, definition, marks};
use crate::dims::value_of;
use crate::i18n::I18n;
use crate::measure::number;

/// Pixels per millimetre of the table at zoom 1: text of [`datum_table::TEXT`] reads as the
/// window's own.
pub const SCALE: f32 = 5.0;

/// A cell edited: row, column, the new text.
pub type Edit = (usize, usize, String);

/// How wide text is at a height, in millimetres, as the table lays it out in this frame.
type Measure<'a> = Box<dyn Fn(&str, f64) -> f64 + 'a>;

/// What the editor asks of its source in a frame.
#[derive(Default)]
pub struct Output {
    pub edits: Vec<Edit>,
    /// Rows to delete, ascending.
    pub delete: Vec<usize>,
    /// A cell whose key is taken by a double click: the row and column, in the whole table's.
    pub start_capture: Option<(usize, usize)>,
}

/// The narrowest a part's field is, in millimetres: an empty part is a sliver to type into.
const FIELD_MIN: f32 = 10.0;

/// The narrowest a column can be dragged, in millimetres: one character and its padding.
const MIN_WIDTH: f64 = 3.0;

/// A cell being edited, and whether its field still has to take the keyboard. With a `part` of
/// the cell's `pieces` only that part is edited (its text is `text`, `pieces` holds the rest),
/// otherwise the whole text of the cell. `caret` is the text cursor, in characters.
struct Editing {
    at: (usize, usize),
    pieces: Vec<Piece>,
    part: Option<(usize, Slot)>,
    text: String,
    caret: usize,
    fresh: bool,
}

impl Editing {
    /// The cell's pieces with the edited text in place.
    fn current(&self) -> Vec<Piece> {
        match self.part {
            Some((i, slot)) => with_part(self.pieces.clone(), i, slot, self.text.clone()),
            None => pieces(&self.text),
        }
    }
}

/// Where an edit ended: the cell the cursor goes to.
#[derive(Clone, Copy)]
enum End {
    Down,
    Right,
    Left,
    Cancel,
}

/// The editor's state: the cursor, the other corner of the selection, the cell being edited and
/// the last error. Row 0 is a header.
#[derive(Default)]
pub struct Editor {
    cursor: (usize, usize),
    anchor: (usize, usize),
    editing: Option<Editing>,
    /// The cell whose fixed set of values is offered now (D377): a list below the cell instead of
    /// typed text.
    choosing: Option<(usize, usize)>,
    /// What the rows are filtered by: a row shows when any of its cells contains it, ignoring
    /// case; empty shows every row.
    filter: String,
    /// Whether the search field had the keyboard in the last frame: the grid's keys, and a letter
    /// typed opening a cell, stay with the field while it does.
    search_focused: bool,
    pub error: Option<String>,
    /// Pixels per millimetre in this frame: [`SCALE`] times the zoom of `settings.json`.
    scale: f32,
    /// Galleys of the drawing text, laid out once per (text, size) and reused every frame (D378).
    text_painter: crate::fonts::TextPainter,
    /// The widths the engineer dragged for the columns (D377), by column, in millimetres; a column
    /// not here keeps its own. They last as long as the editor does.
    widths: BTreeMap<usize, f64>,
}

/// A cell that takes its key by a double click rather than typed text, and the cell waiting for
/// one now (D376). The editor knows nothing of keys: the source says which cells these are and
/// what the waiting one shows meanwhile.
pub struct Capture<'a> {
    /// Whether the cell is taken by a double click.
    pub cell: &'a dyn Fn(usize, usize) -> bool,
    /// The cell waiting for a key, and the prompt it shows in place of its value.
    pub at: Option<((usize, usize), &'a str)>,
}

/// What the source adds to the grid (D376, D377): the hint of a hovered cell, the cells taken by
/// a double click with the one waiting for a key, and the cells whose value is one of a fixed set.
#[derive(Default)]
pub struct Extra<'a> {
    pub hover: Option<&'a dyn Fn(usize, usize) -> String>,
    pub capture: Option<&'a Capture<'a>>,
    /// The values a cell takes, empty for a cell typed into: editing such a cell offers the set
    /// instead of a text field.
    pub choices: Option<&'a dyn Fn(usize, usize) -> Vec<String>>,
}

impl Editor {
    /// The grid of `table`. `editable(row, column)` says which cells can be changed, also for
    /// rows beyond the table: a paste may reach past its last row. `extra` gives the hints, the
    /// cells taken by a double click and the cells whose values are a fixed set; the default adds
    /// none.
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        table: &Table,
        editable: &dyn Fn(usize, usize) -> bool,
        zoom: f32,
        i18n: &I18n,
        extra: &Extra,
    ) -> Output {
        self.scale = SCALE * zoom;
        // The rows the filter keeps, in original coordinates; without a filter the table is shown
        // row for row and nothing is mapped.
        let original_rows = table.rows().len();
        let map = if self.filter.is_empty() { Vec::new() } else { row_map(table, &self.filter) };
        let shown = (!map.is_empty()).then(|| rows_of(table, &map));
        let table = shown.as_ref().unwrap_or(table);
        // The cell waiting for a key shows the prompt in its place (D376).
        let prompted = capture_prompt(table, &map, extra.capture.and_then(|c| c.at));
        let table = prompted.as_ref().unwrap_or(table);
        let original = |r: usize| original_row(&map, original_rows, r);
        // The source counts rows from the whole table, the editor from the rows it shows.
        let editable = |r: usize, c: usize| editable(original(r), c);
        // The values of a cell that takes a fixed set, in the whole table's rows (D377).
        let choices = |r: usize, c: usize| extra.choices.map_or_else(Vec::new, |f| f(original(r), c));
        // The widths the engineer dragged (D377) and, for a header too wide for its column, a
        // taller header row: one clone of the table holds both.
        let mut shaped = (!self.widths.is_empty()).then(|| {
            let mut t = table.clone();
            for (&column, &width) in &self.widths {
                t.set_width(column, width);
            }
            t
        });
        let table = {
            let base = shaped.as_ref().unwrap_or(table);
            let (lay, width) = (layout(base), self.width(ui));
            let width = width.as_ref();
            let wide = (0..base.columns().len())
                .any(|c| lay.cell(0, c).is_some_and(|cell| datum_table::two_lines(base.cell(0, c), cell, datum_table::TEXT, width).is_some()));
            if wide {
                shaped.get_or_insert_with(|| table.clone()).set_height(0, datum_table::TWO_LINE_ROW);
            }
            shaped.as_ref().unwrap_or(table)
        };
        let lay = layout(table);
        let (rows, columns) = (table.rows().len(), table.columns().len());
        let clamp = |(r, c): (usize, usize)| (r.min(rows.saturating_sub(1)), c.min(columns.saturating_sub(1)));
        (self.cursor, self.anchor) = (clamp(self.cursor), clamp(self.anchor));
        let mut out = Output::default();
        let can = editable(self.cursor.0, self.cursor.1);
        // Taken from the last frame before the field, which may give up the focus itself (Escape),
        // so that this frame's keys stay where they began.
        let typing = std::mem::take(&mut self.search_focused);
        let id = ui.make_persistent_id("datum_table_search");
        let mut fraction = false;
        ui.horizontal(|ui| {
            let button = ui.add_enabled(can, Button::new(i18n.t("table-fraction", "Fraction")));
            // Pressing it ends the field's focus, so while a cell is edited it acts on the press, with the
            // text cursor the field still has.
            let pressed = ui.input(|i| i.pointer.primary_pressed());
            fraction = can && if self.editing.is_some() { button.hovered() && pressed } else { button.clicked() };
            let search = ui
                .add(egui::TextEdit::singleline(&mut self.filter).id(id).hint_text(i18n.t("table-search", "Search all cells")).desired_width(180.0));
            self.search_focused = search.has_focus();
        });
        if fraction {
            self.add_fraction(table);
        }
        // Escape in the field clears the filter; the rows it keeps change next frame.
        if typing && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            self.filter.clear();
        }
        let moved = self.editing.is_none()
            && self.choosing.is_none()
            && !typing
            && ui.input(|i| i.viewport().focused != Some(false))
            && self.keys(ui, table, &editable, &choices, &mut out);
        let error = ui.visuals().error_fg_color;
        let mut chooser = None;
        let line = ui.spacing().interact_size.y + ui.spacing().item_spacing.y;
        let area = egui::ScrollArea::both().auto_shrink([false, false]).max_width(ui.available_width());
        area.max_height((ui.available_height() - line).max(0.0)).show(ui, |ui| {
            let size = lay.size();
            let (rect, mut resp) = ui.allocate_exact_size(Vec2::new(size[0] as f32, size[1] as f32) * self.scale, Sense::click_and_drag());
            let scale = self.scale;
            let on_screen = |r| on_screen(rect.min, scale, r);
            let cell_rect = |at: (usize, usize)| lay.cell(at.0, at.1).map(on_screen).unwrap_or(Rect::NOTHING);
            let mm = |p: Pos2| [f64::from((p.x - rect.min.x) / scale), f64::from((p.y - rect.min.y) / scale)];
            let at = |p: Pos2| lay.at(mm(p));
            let laid = self.laid_out(ui, table, &lay);
            self.paint(ui, table, &editable, &lay, &laid, rect);
            // A column's right edge in the header: dragged, it takes the width the engineer gives
            // it (D377); a double click gives the column its own width back.
            for c in 0..columns {
                let head = cell_rect((0, c));
                let edge = Rect::from_center_size(Pos2::new(head.right(), head.center().y), Vec2::new(10.0, head.height()));
                let handle = ui.interact(edge, ui.id().with(("datum_table_width", c)), Sense::click_and_drag());
                if handle.hovered() || handle.dragged() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
                }
                if handle.dragged() {
                    let width = table.columns()[c] + f64::from(handle.drag_delta().x) / f64::from(scale);
                    self.widths.insert(c, width.max(MIN_WIDTH));
                }
                if handle.double_clicked() {
                    self.widths.remove(&c);
                }
            }
            // The cell under the pointer: the source's hint and, when the text does not fit, the
            // text itself (D376, D377), the source's hint first.
            if let Some((r, c)) = ui.input(|i| i.pointer.hover_pos()).and_then(at) {
                let mut hints = Vec::new();
                if let Some(hover) = extra.hover {
                    let text = hover(original(r), c);
                    if !text.is_empty() {
                        hints.push(text);
                    }
                }
                if cut_off(table, &lay, &laid, (r, c)) {
                    let full = table.cell(r, c);
                    if !full.is_empty() {
                        hints.push(full.to_string());
                    }
                }
                if !hints.is_empty() {
                    resp = resp.on_hover_text(hints.join("\n\n"));
                }
            }
            if let Some(at) = self.choosing {
                let options = choices(at.0, at.1);
                if lay.cell(at.0, at.1).is_some() && !options.is_empty() {
                    chooser = Some((at, cell_rect(at), options));
                } else {
                    self.choosing = None;
                }
            }
            if moved {
                ui.scroll_to_rect(cell_rect(self.cursor), None);
            }
            if let Some(e) = &self.editing {
                let (area, font) = match e.part {
                    Some((i, slot)) => {
                        let b = laid[e.at.0 * columns + e.at.1].1.boxes.iter().find(|b| b.piece == i && b.slot == slot);
                        let b = b.map_or(Rect::NOTHING, |b| on_screen(b.rect));
                        let size = Vec2::new(b.width().max(FIELD_MIN * scale), b.height().max(ui.spacing().interact_size.y));
                        (Rect::from_center_size(b.center() + Vec2::new((size.x - b.width()) / 2.0, 0.0), size), b.height())
                    }
                    None => (cell_rect(e.at), datum_table::TEXT as f32 * scale),
                };
                let font = FontId::new(font, TextStyle::Body.resolve(ui.style()).family);
                self.field(ui, area, font, (rows, columns), &mut out);
            }
            let (pressed, secondary, shift, pos) =
                ui.input(|i| (i.pointer.primary_pressed(), i.pointer.secondary_pressed(), i.modifiers.shift, i.pointer.interact_pos()));
            if resp.contains_pointer()
                && let Some(c) = pos.and_then(at)
            {
                if pressed {
                    self.cursor = c;
                    if !shift {
                        self.anchor = c;
                    }
                } else if secondary && !self.selected(c) {
                    (self.cursor, self.anchor) = (c, c);
                }
            }
            if resp.dragged_by(egui::PointerButton::Primary)
                && let Some(c) = pos.and_then(at)
            {
                self.cursor = c;
            }
            if resp.double_clicked() {
                if extra.capture.is_some_and(|c| (c.cell)(original(self.cursor.0), self.cursor.1)) {
                    out.start_capture = Some(self.cursor);
                } else if editable(self.cursor.0, self.cursor.1) {
                    if choices(self.cursor.0, self.cursor.1).is_empty() {
                        let hit = pos.and_then(|p| laid[self.cursor.0 * columns + self.cursor.1].1.at(mm(p)));
                        self.start(table, self.cursor, hit.map(|b| (b.piece, b.slot)));
                    } else {
                        self.choosing = Some(self.cursor);
                    }
                }
            }
            resp.context_menu(|ui| {
                if ui.button(i18n.t("table-delete-rows", "Delete rows")).clicked() {
                    out.delete = self.selected_rows();
                    ui.close();
                }
            });
        });
        // A cell whose value is one of a fixed set offers them below it (D377): a click picks one,
        // a click elsewhere or Esc leaves the value as it is.
        if let Some(((row, column), rect, mut options)) = chooser {
            let current = table.cell(row, column).to_string();
            if !current.is_empty() && !options.contains(&current) {
                options.insert(0, current.clone());
            }
            let mut chosen = false;
            let area = egui::Area::new(ui.id().with("datum_table_choices"))
                .fixed_pos(rect.left_bottom() + Vec2::new(0.0, 2.0))
                .order(egui::Order::Foreground)
                .show(ui.ctx(), |ui| {
                    egui::Frame::popup(ui.style()).show(ui, |ui| {
                        ui.set_min_width(rect.width());
                        for option in &options {
                            if ui.selectable_label(option == &current, option.as_str()).clicked() {
                                out.edits.push((row, column, option.clone()));
                                chosen = true;
                            }
                        }
                    });
                });
            let popup = area.response.rect;
            let outside = ui.ctx().input(|i| i.pointer.any_pressed() && !i.pointer.interact_pos().is_some_and(|p| popup.contains(p)));
            let esc = ui.ctx().input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape));
            if chosen || outside || esc {
                self.choosing = None;
            }
        }
        if let Some(e) = &self.error {
            ui.colored_label(error, e);
        }
        // What the source is told of the rows as the whole table numbers them.
        to_original(&mut out, &map, original_rows);
        out
    }

    fn selected(&self, (r, c): (usize, usize)) -> bool {
        let (r0, r1) = (self.cursor.0.min(self.anchor.0), self.cursor.0.max(self.anchor.0));
        let (c0, c1) = (self.cursor.1.min(self.anchor.1), self.cursor.1.max(self.anchor.1));
        (r0..=r1).contains(&r) && (c0..=c1).contains(&c)
    }

    fn selected_rows(&self) -> Vec<usize> {
        (self.cursor.0.min(self.anchor.0)..=self.cursor.0.max(self.anchor.0)).collect()
    }

    /// How wide text is at a height, in millimetres: the drawing font's metrics when it is
    /// loaded (D378), the window's font and scale otherwise.
    fn width<'a>(&self, ui: &'a egui::Ui) -> Measure<'a> {
        if let Some(measure) = crate::fonts::measure() {
            return Box::new(measure);
        }
        let (font, scale) = (TextStyle::Body.resolve(ui.style()).family, self.scale);
        Box::new(move |t: &str, h: f64| {
            let galley = ui.painter().layout_no_wrap(t.to_string(), FontId::new(h as f32 * scale, font.clone()), Color32::PLACEHOLDER);
            f64::from(galley.size().x / scale)
        })
    }

    /// Every cell's pieces and where they go, the edited cell's with the text typed so far.
    fn laid_out(&self, ui: &egui::Ui, table: &Table, lay: &datum_table::Layout) -> Vec<(Vec<Piece>, Line)> {
        let width = self.width(ui);
        let width = width.as_ref();
        let edited = self.editing.as_ref().filter(|e| e.part.is_some());
        let (rows, columns) = (table.rows().len(), table.columns().len());
        (0..rows * columns)
            .map(|k| {
                let at = (k / columns, k % columns);
                let cell = lay.cell(at.0, at.1);
                if at.0 == 0
                    && let Some(two) = cell.and_then(|cell| datum_table::two_lines(table.cell(0, at.1), cell, datum_table::TEXT, width))
                {
                    return two;
                }
                let ps = edited.filter(|e| e.at == at).map_or_else(|| pieces(table.cell(at.0, at.1)), Editing::current);
                let line = cell.map(|cell| place(&ps, cell, datum_table::TEXT, width)).unwrap_or_default();
                (ps, line)
            })
            .collect()
    }

    /// Editing the cell `at`: its first part if it has a fraction, or `hit`, the part clicked;
    /// the whole text otherwise.
    fn start(&mut self, table: &Table, at: (usize, usize), hit: Option<(usize, Slot)>) {
        let mut ps = pieces(table.cell(at.0, at.1));
        let first = match ps.first() {
            Some(Piece::Fraction { .. }) => Slot::Over,
            _ => Slot::Text,
        };
        let part = ps.iter().any(|p| matches!(p, Piece::Fraction { .. })).then_some(hit.unwrap_or((0, first)));
        let text = match part {
            Some((i, slot)) => std::mem::take(part_mut(&mut ps[i], slot)),
            None => table.cell(at.0, at.1).to_string(),
        };
        self.editing = Some(Editing { at, pieces: ps, part, caret: text.chars().count(), text, fresh: true });
    }

    /// Editing the cursor cell, starting from `text`, which replaces its own.
    fn edit(&mut self, text: String) {
        self.editing = Some(Editing { at: self.cursor, pieces: Vec::new(), part: None, caret: text.chars().count(), text, fresh: true });
    }

    /// The Fraction button: a new empty fraction at the text cursor of the part being edited, or at
    /// the end of the cursor cell's line; its upper part is edited next.
    fn add_fraction(&mut self, table: &Table) {
        let (at, ps, new) = match self.editing.take() {
            Some(Editing { at, pieces, part: Some((i, slot)), text, caret, .. }) => {
                let (ps, new) = split_text(with_part(pieces, i, slot, text), i, caret);
                (at, ps, new)
            }
            e => {
                let at = e.as_ref().map_or(self.cursor, |e| e.at);
                let ps = pieces(&e.map_or_else(|| table.cell(at.0, at.1).to_string(), |e| e.text));
                let n = ps.len();
                let (ps, new) = insert_fraction(ps, n);
                (at, ps, new)
            }
        };
        self.editing = Some(Editing { at, pieces: ps, part: Some((new, Slot::Over)), text: String::new(), caret: 0, fresh: true });
    }

    /// Moves the cursor by `(dr, dc)`; `extend` keeps the selection's other corner.
    fn step(&mut self, (dr, dc): (isize, isize), (rows, columns): (usize, usize), extend: bool) {
        let to = |v: usize, d: isize, n: usize| v.saturating_add_signed(d).min(n.saturating_sub(1));
        self.cursor = (to(self.cursor.0, dr, rows), to(self.cursor.1, dc, columns));
        if !extend {
            self.anchor = self.cursor;
        }
    }

    /// The cursor one cell on in reading order (`forward`) or back, wrapping to the next row.
    fn next(&mut self, (rows, columns): (usize, usize), forward: bool) {
        let (r, c) = self.cursor;
        let at = if forward {
            if c + 1 < columns { (r, c + 1) } else { (r + 1, 0) }
        } else if c > 0 {
            (r, c - 1)
        } else {
            (r.saturating_sub(1), columns - 1)
        };
        self.cursor = (at.0.min(rows - 1), at.1);
        self.anchor = self.cursor;
    }

    /// The keys while no cell is edited. Whether the cursor moved.
    fn keys(
        &mut self,
        ui: &egui::Ui,
        table: &Table,
        editable: &dyn Fn(usize, usize) -> bool,
        choices: &dyn Fn(usize, usize) -> Vec<String>,
        out: &mut Output,
    ) -> bool {
        let before = self.cursor;
        let size = (table.rows().len(), table.columns().len());
        for (key, d) in [(Key::ArrowUp, (-1, 0)), (Key::ArrowDown, (1, 0)), (Key::ArrowLeft, (0, -1)), (Key::ArrowRight, (0, 1))] {
            if ui.input_mut(|i| i.consume_key(Modifiers::SHIFT, key)) {
                self.step(d, size, true);
            } else if ui.input_mut(|i| i.consume_key(Modifiers::NONE, key)) {
                self.step(d, size, false);
            }
        }
        if ui.input_mut(|i| i.consume_key(Modifiers::SHIFT, Key::Tab)) {
            self.next(size, false);
        } else if ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Tab)) {
            self.next(size, true);
        }
        let (r, c) = self.cursor;
        if (ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter)) | ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::F2)))
            && editable(r, c)
        {
            if choices(r, c).is_empty() {
                self.start(table, (r, c), None);
            } else {
                self.choosing = Some((r, c));
            }
        }
        if ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Delete)) {
            // Whole rows selected: they go, as the menu's Delete rows; else the cells are cleared.
            let columns = table.columns().len();
            if columns > 1 && self.cursor.1.min(self.anchor.1) == 0 && self.cursor.1.max(self.anchor.1) == columns - 1 {
                out.delete = self.selected_rows();
            } else {
                out.edits.extend(self.cells().filter(|&(r, c)| editable(r, c)).map(|(r, c)| (r, c, String::new())));
            }
        }
        if ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::Minus)) {
            out.delete = self.selected_rows();
        }
        let events = ui.input(|i| i.events.clone());
        for e in events {
            match e {
                Event::Copy => ui.ctx().copy_text(table.copy(self.anchor, self.cursor)),
                // Cut, as in Excel: copied, then cleared where it can be.
                Event::Cut => {
                    ui.ctx().copy_text(table.copy(self.anchor, self.cursor));
                    out.edits.extend(self.cells().filter(|&(r, c)| editable(r, c)).map(|(r, c)| (r, c, String::new())));
                }
                Event::Paste(text) => {
                    for (dr, row) in parse_tsv(&text).into_iter().enumerate() {
                        for (dc, cell) in row.into_iter().enumerate() {
                            let (r, c) = (self.cursor.0 + dr, self.cursor.1 + dc);
                            if c < table.columns().len() && editable(r, c) {
                                out.edits.push((r, c, cell));
                            }
                        }
                    }
                }
                // A character typed replaces the cell's text; the field must not get it again.
                // A cell whose values are fixed opens its list instead (D377).
                Event::Text(s) if editable(r, c) && !s.chars().all(char::is_control) => {
                    ui.input_mut(|i| i.events.retain(|e| !matches!(e, Event::Text(_))));
                    if choices(r, c).is_empty() {
                        self.edit(s);
                    } else {
                        self.choosing = Some((r, c));
                    }
                }
                _ => {}
            }
        }
        self.cursor != before
    }

    /// The cells of the selection, row by row.
    fn cells(&self) -> impl Iterator<Item = (usize, usize)> {
        let (r0, r1) = (self.cursor.0.min(self.anchor.0), self.cursor.0.max(self.anchor.0));
        let (c0, c1) = (self.cursor.1.min(self.anchor.1), self.cursor.1.max(self.anchor.1));
        (r0..=r1).flat_map(move |r| (c0..=c1).map(move |c| (r, c)))
    }

    /// The text field over the cell or the part being edited, in `font`, as the cell's text is:
    /// Enter, Tab and Esc end it (read before the field, which would take them), a click elsewhere
    /// keeps what was typed.
    fn field(&mut self, ui: &mut egui::Ui, area: Rect, font: FontId, (rows, columns): (usize, usize), out: &mut Output) {
        let id = egui::Id::new("datum_table_field");
        let end = ui.input_mut(|i| {
            if i.consume_key(Modifiers::NONE, Key::Enter) {
                Some(End::Down)
            } else if i.consume_key(Modifiers::SHIFT, Key::Tab) {
                Some(End::Left)
            } else if i.consume_key(Modifiers::NONE, Key::Tab) {
                Some(End::Right)
            } else if i.consume_key(Modifiers::NONE, Key::Escape) {
                Some(End::Cancel)
            } else {
                None
            }
        });
        let Some(editing) = &mut self.editing else { return };
        if editing.fresh {
            ui.memory_mut(|m| m.request_focus(id));
        }
        let field = egui::TextEdit::singleline(&mut editing.text).id(id).lock_focus(true).desired_width(area.width()).font(font);
        let r = ui.put(area, field);
        editing.fresh &= !r.has_focus();
        if let Some(range) = egui::TextEdit::load_state(ui.ctx(), id).and_then(|s| s.cursor.char_range()) {
            editing.caret = range.primary.index.0;
        }
        if end.is_none() && (editing.fresh || !r.lost_focus()) {
            return;
        }
        let Some(editing) = self.editing.take() else { return };
        if !matches!(end, Some(End::Cancel)) {
            let text = if editing.part.is_some() { text_of(&editing.current()) } else { editing.text };
            out.edits.push((editing.at.0, editing.at.1, text));
        }
        let by = match end {
            Some(End::Down) => (1, 0),
            _ => (0, 0),
        };
        match end {
            Some(End::Right) => self.next((rows, columns), true),
            Some(End::Left) => self.next((rows, columns), false),
            _ => self.step(by, (rows, columns), false),
        }
    }

    fn paint(
        &mut self,
        ui: &egui::Ui,
        table: &Table,
        editable: &dyn Fn(usize, usize) -> bool,
        lay: &datum_table::Layout,
        laid: &[(Vec<Piece>, Line)],
        rect: Rect,
    ) {
        let on_screen = |r| on_screen(rect.min, self.scale, r);
        let v = ui.visuals();
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 0.0, v.extreme_bg_color);
        if let Some(h) = lay.cell(0, 0).zip(lay.cell(0, table.columns().len() - 1)) {
            painter.rect_filled(on_screen(datum_table::Rect { w: h.1.x + h.1.w - h.0.x, ..h.0 }), 0.0, v.widgets.noninteractive.weak_bg_fill);
        }
        let corner = |at: (usize, usize)| lay.cell(at.0, at.1).map(on_screen).unwrap_or(Rect::NOTHING);
        painter.rect_filled(corner(self.anchor).union(corner(self.cursor)), 0.0, v.selection.bg_fill.gamma_multiply(0.5));
        let grid = Stroke::new(1.0, v.widgets.noninteractive.bg_stroke.color);
        let p = |[x, y]: [f64; 2]| rect.min + Vec2::new(x as f32, y as f32) * self.scale;
        for [from, to] in &lay.lines {
            painter.line_segment([p(*from), p(*to)], grid);
        }
        let font = TextStyle::Body.resolve(ui.style());
        let gost = crate::fonts::ready(ui.ctx());
        let columns = table.columns().len();
        for r in 0..table.rows().len() {
            for c in 0..columns {
                let cell = corner((r, c));
                let color = if r == 0 {
                    v.strong_text_color()
                } else if editable(r, c) {
                    v.text_color()
                } else {
                    v.weak_text_color()
                };
                let clip = painter.with_clip_rect(cell.intersect(rect));
                let (ps, line) = &laid[r * columns + c];
                for b in &line.boxes {
                    let area = on_screen(b.rect);
                    let text = part(&ps[b.piece], b.slot);
                    if gost {
                        // The cell's text in the drawing font, its box the cap box (D378).
                        self.text_painter.paint(&clip, area, self.scale, b.rect.h, text, color);
                    } else {
                        clip.text(area.center(), Align2::CENTER_CENTER, text, FontId::new(area.height(), font.family.clone()), color);
                    }
                }
                for [from, to] in &line.bars {
                    clip.line_segment([p(*from), p(*to)], Stroke::new(1.0, color));
                }
            }
        }
        painter.rect_stroke(corner(self.cursor), 0.0, Stroke::new(2.0, v.selection.stroke.color), StrokeKind::Inside);
    }
}

/// The rows of `table` the filter keeps: the header (row 0) always, then every row with a cell
/// that contains `filter` as a substring, ignoring case, in their order.
fn row_map(table: &Table, filter: &str) -> Vec<usize> {
    let query = filter.to_lowercase();
    let columns = table.columns().len();
    (0..table.rows().len()).filter(|&r| r == 0 || (0..columns).any(|c| table.cell(r, c).to_lowercase().contains(&query))).collect()
}

/// Rows `map` of `table` as a table of their own: the same columns, the heights and the cells of
/// those rows.
fn rows_of(table: &Table, map: &[usize]) -> Table {
    let mut t = Table::new(table.columns().to_vec(), map.len());
    for (k, &r) in map.iter().enumerate() {
        if let Some(&height) = table.rows().get(r) {
            t.set_height(k, height);
        }
        for c in 0..table.columns().len() {
            t.set(k, c, table.cell(r, c));
        }
    }
    t
}

/// `table` (its rows as shown) with the cell waiting for a key showing `prompt` in place of its
/// value; `map` maps the shown rows to the whole table's, empty when nothing is filtered (D376).
fn capture_prompt(table: &Table, map: &[usize], at: Option<((usize, usize), &str)>) -> Option<Table> {
    let ((row, column), prompt) = at?;
    let row = if map.is_empty() { row } else { map.iter().position(|&o| o == row)? };
    let mut t = table.clone();
    t.set(row, column, prompt);
    Some(t)
}

/// Whether the text laid out for cell `at` runs past the cell's right edge: it is drawn cut
/// (D377).
fn cut_off(table: &Table, lay: &datum_table::Layout, laid: &[(Vec<Piece>, Line)], at: (usize, usize)) -> bool {
    let (Some(cell), Some((_, line))) = (lay.cell(at.0, at.1), laid.get(at.0 * table.columns().len() + at.1)) else {
        return false;
    };
    line.boxes.iter().any(|b| b.rect.x + b.rect.w > cell.x + cell.w)
}

/// The original row of displayed row `r` while `map` is what the filter shows: the mapped one;
/// without a filter, `r` itself; past the rows shown (a paste may reach beyond the last),
/// `original_rows + k` — the source's new-entry zone, where the table's own rows end. A source
/// counts rows from the whole table, so every row it is told or asked about is one of this
/// table's.
fn original_row(map: &[usize], original_rows: usize, r: usize) -> usize {
    match map.get(r) {
        Some(&o) => o,
        None if map.is_empty() => r,
        None => original_rows + (r - map.len()),
    }
}

/// `out` with every row in the whole table's coordinates, `map` being the rows shown.
fn to_original(out: &mut Output, map: &[usize], original_rows: usize) {
    for edit in &mut out.edits {
        edit.0 = original_row(map, original_rows, edit.0);
    }
    for row in &mut out.delete {
        *row = original_row(map, original_rows, *row);
    }
    if let Some((row, _)) = &mut out.start_capture {
        *row = original_row(map, original_rows, *row);
    }
}

/// Where table rectangle `r` (millimetres) is on screen at `scale` pixels per millimetre, the
/// table's top left being `origin`.
fn on_screen(origin: Pos2, scale: f32, r: datum_table::Rect) -> Rect {
    Rect::from_min_size(origin + Vec2::new(r.x as f32, r.y as f32) * scale, Vec2::new(r.w as f32, r.h as f32) * scale)
}

/// The text of `piece`'s part `slot`.
fn part(piece: &Piece, slot: Slot) -> &str {
    match (piece, slot) {
        (Piece::Text(t), _) => t,
        (Piece::Fraction { under, .. }, Slot::Under) => under,
        (Piece::Fraction { over, .. }, _) => over,
    }
}

fn part_mut(piece: &mut Piece, slot: Slot) -> &mut String {
    match (piece, slot) {
        (Piece::Text(t), _) => t,
        (Piece::Fraction { under, .. }, Slot::Under) => under,
        (Piece::Fraction { over, .. }, _) => over,
    }
}

/// `pieces` with the text of piece `i`'s part `slot` replaced.
fn with_part(mut pieces: Vec<Piece>, i: usize, slot: Slot, text: String) -> Vec<Piece> {
    *part_mut(&mut pieces[i], slot) = text;
    pieces
}

/// `pieces` with an empty fraction inserted at `index`, and `index`.
fn insert_fraction(mut pieces: Vec<Piece>, index: usize) -> (Vec<Piece>, usize) {
    pieces.insert(index, Piece::Fraction { over: String::new(), under: String::new() });
    (pieces, index)
}

/// `pieces` with an empty fraction where text piece `i` is cut at character `caret`, and the
/// fraction's index; after piece `i` if that is a fraction.
fn split_text(mut pieces: Vec<Piece>, i: usize, caret: usize) -> (Vec<Piece>, usize) {
    let Piece::Text(text) = &pieces[i] else { return insert_fraction(pieces, i + 1) };
    let cut = text.char_indices().nth(caret).map_or(text.len(), |(b, _)| b);
    let (before, after) = (text[..cut].to_string(), text[cut..].to_string());
    let mut new = i;
    let mut parts = Vec::new();
    if !before.is_empty() {
        parts.push(Piece::Text(before));
        new += 1;
    }
    parts.push(Piece::Fraction { over: String::new(), under: String::new() });
    if !after.is_empty() {
        parts.push(Piece::Text(after));
    }
    pieces.splice(i..=i, parts);
    (pieces, new)
}

/// The columns of the parameters table, in millimetres: name, value, result.
const WIDTHS: [f64; 3] = [30.0, 50.0, 25.0];

/// The cells of a new row as typed so far, by column; may be shorter than the columns.
pub type Pending = Vec<String>;

/// Shows `pending` in the last row of `t`, the new row's.
fn show_pending(t: &mut Table, pending: &Pending, columns: usize) {
    let last = t.rows().len() - 1;
    for (c, text) in pending.iter().enumerate().take(columns) {
        t.set(last, c, text.as_str());
    }
}

/// The model's parameters (`inspect`) as a table: a header, a row for each parameter and a last,
/// empty row for a new one, which shows what was typed in it so far (`pending`).
pub fn parameters(inspect: &Json, pending: &Pending, i18n: &I18n) -> Table {
    let params = inspect["parameters"].as_object();
    let mut t = Table::new(WIDTHS.to_vec(), params.map_or(0, |p| p.len()) + 2);
    t.set(0, 0, i18n.t("table-name", "Name"));
    t.set(0, 1, i18n.t("table-value", "Value"));
    t.set(0, 2, i18n.t("table-result", "Result"));
    for (k, (name, p)) in params.into_iter().flatten().enumerate() {
        t.set(k + 1, 0, name.as_str());
        t.set(k + 1, 1, definition(&p["definition"]));
        t.set(k + 1, 2, p["value"].as_f64().map(number).or_else(|| p["error"].as_str().map(String::from)).unwrap_or_default());
    }
    show_pending(&mut t, pending, 2);
    t
}

/// The cells of a parameters table of `rows` rows that can be edited: the values, and the new
/// row's name; the new row is the last and any beyond it.
pub fn editable(rows: usize) -> impl Fn(usize, usize) -> bool {
    move |r, c| (c == 1 && r >= 1) || (c == 0 && r + 1 >= rows)
}

/// The new rows the edits reach: the rows from `first_new`, the columns below `columns`. The
/// first new row starts from `pending`, the others empty.
fn new_rows(pending: &Pending, first_new: usize, columns: usize, edits: &[Edit]) -> BTreeMap<usize, Pending> {
    let mut new: BTreeMap<usize, Pending> = BTreeMap::new();
    for (r, c, text) in edits.iter().filter(|(r, c, _)| *r >= first_new && *c < columns) {
        let row = new.entry(*r).or_insert_with(|| {
            let mut row = if *r == first_new { pending.clone() } else { Vec::new() };
            row.resize(columns, String::new());
            row
        });
        row[*c].clone_from(text);
    }
    new
}

/// Finishes the new rows: the name (cell 0) is trimmed, the first new row is kept in `pending`
/// and an unnamed row waits. A name in `names` is an error (`taken` says it) and the row stays;
/// otherwise `request` makes the request of the row, or says why not, and the row stays. A row
/// sent takes its name; the first is cleared from `pending`. The second is the last error.
fn finish_new_rows<T>(
    new: BTreeMap<usize, Pending>,
    first_new: usize,
    pending: &mut Pending,
    names: &mut Vec<String>,
    taken: impl Fn(&str) -> String,
    mut request: impl FnMut(&Pending) -> Result<T, String>,
) -> (Vec<T>, Option<String>) {
    let (mut sent, mut error) = (Vec::new(), None);
    for (r, mut row) in new {
        row[0] = row[0].trim().to_string();
        if r == first_new {
            pending.clone_from(&row);
        }
        if row[0].is_empty() {
            continue;
        }
        if names.contains(&row[0]) {
            error = Some(taken(&row[0]));
            continue;
        }
        match request(&row) {
            Err(why) => error = Some(why),
            Ok(req) => {
                if r == first_new {
                    pending.clear();
                }
                names.push(row[0].clone());
                sent.push(req);
            }
        }
    }
    (sent, error)
}

/// What the edits do: `SetParameter` for a changed value and for each new parameter. A new
/// row's name and value typed in separate edits wait in `pending`, the first new row's, until
/// there is a name. The second is why nothing was sent, if a name was taken.
pub fn parameter_requests(inspect: &Json, pending: &mut Pending, edits: &[Edit], i18n: &I18n) -> (Vec<Request>, Option<String>) {
    let params: Vec<(&String, &Json)> = inspect["parameters"].as_object().into_iter().flatten().collect();
    let mut sent = Vec::new();
    for (r, c, text) in edits {
        // Whether the value is changed is the model's to see; a parameter needs one.
        if let (Some((name, p)), 1) = (r.checked_sub(1).and_then(|k| params.get(k)), c)
            && !text.trim().is_empty()
            && *text != definition(&p["definition"])
        {
            sent.push(Request::SetParameter((*name).clone(), value_of(text)));
        }
    }
    let mut names: Vec<String> = params.iter().map(|(n, _)| (*n).clone()).collect();
    let (added, error) = finish_new_rows(
        new_rows(pending, params.len() + 1, 2, edits),
        params.len() + 1,
        pending,
        &mut names,
        |name| i18n.f("table-taken", "`{ $name }` is a parameter already", &[("name", name)]),
        |row| Ok(Request::SetParameter(row[0].clone(), value_of(if row[1].trim().is_empty() { "0" } else { &row[1] }))),
    );
    sent.extend(added);
    (sent, error)
}

/// The commands removing the parameters in `rows` of the table. In a variant only its own can
/// be removed, as in the side bar.
pub fn remove_requests(inspect: &Json, rows: &[usize]) -> Vec<Request> {
    let own = marks(inspect).3;
    let level = inspect["level"].as_str();
    let params: Vec<&String> = inspect["parameters"].as_object().into_iter().flat_map(|p| p.keys()).collect();
    rows.iter()
        .filter_map(|r| params.get(r.checked_sub(1)?))
        .filter(|name| level.is_none() || own.contains(name))
        .map(|name| Request::Command("remove_parameter", json!({"name": name})))
        .collect()
}

/// What the table window shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Source {
    #[default]
    Parameters,
    Materials,
    Rules,
    /// The punch press's tools (D250).
    Tools,
    /// The presets of the element being kept in the library.
    Presets,
    /// The window's settings (D376): the keys, the interface and the settings file.
    Settings,
}

impl Source {
    /// The persisted window identity, independent of its translated title.
    pub(crate) fn window_key(self) -> &'static str {
        match self {
            Self::Parameters => "table.parameters",
            Self::Materials => "table.materials",
            Self::Rules => "table.rules",
            Self::Tools => "table.tools",
            Self::Presets => "table.presets",
            Self::Settings => "table.settings",
        }
    }
}

/// A library level shown as a table: its `keys` are the columns, `widths` in millimetres.
pub struct Records {
    level: &'static str,
    keys: &'static [&'static str],
    widths: &'static [f64],
}

pub const MATERIALS: Records =
    Records { level: "material", keys: &["name", "designation", "density", "description"], widths: &[30.0, 90.0, 35.0, 50.0] };

/// The rules of one material: the `material` key is not a column.
pub const RULES: Records = Records {
    level: "rule",
    keys: &[
        "name",
        "kind",
        "thickness",
        "radius",
        "k_factor",
        "corner_gap",
        "relief_diameter",
        "bend_relief_width",
        "bend_relief_depth",
        "kerf",
        "description",
    ],
    widths: &[35.0, 25.0, 25.0, 45.0, 20.0, 40.0, 40.0, 40.0, 40.0, 40.0, 50.0],
};

/// The punch press's tools (D250). All roll for now: `kind` is not a column.
pub const TOOLS: Records = Records {
    level: "tool",
    keys: &["name", "diameter", "depth", "shoulder", "min_length", "description"],
    widths: &[35.0, 25.0, 25.0, 30.0, 35.0, 50.0],
};

impl Records {
    fn is_rule(&self) -> bool {
        self.level == RULES.level
    }

    fn is_tool(&self) -> bool {
        self.level == TOOLS.level
    }
}

/// The header of the column of `key`.
fn header<'a>(key: &str, i18n: &'a I18n) -> &'a str {
    match key {
        "name" => i18n.t("table-name", "Name"),
        "designation" => i18n.t("table-designation", "Designation"),
        "density" => i18n.t("table-density", "Density (kg/m³)"),
        "description" => i18n.t("table-description", "Description"),
        "kind" => i18n.t("table-kind", "Kind"),
        "thickness" => i18n.t("table-thickness", "Thickness (mm)"),
        "k_factor" => i18n.t("table-k-factor", "K-factor"),
        "corner_gap" => i18n.t("table-corner-gap", "Corner gap (mm or of t)"),
        "relief_diameter" => i18n.t("table-relief", "Relief Ø (mm or of t)"),
        "bend_relief_width" => i18n.t("table-bend-relief-width", "Bend relief width (mm or of t)"),
        "bend_relief_depth" => i18n.t("table-bend-relief-depth", "Bend relief depth (mm or of t)"),
        "kerf" => i18n.t("table-kerf", "Cut width (mm or of t)"),
        "diameter" => i18n.t("table-tool-diameter", "Diameter (mm)"),
        "depth" => i18n.t("table-tool-depth", "Depth (mm)"),
        "shoulder" => i18n.t("table-tool-shoulder", "Shoulder R (mm)"),
        "min_length" => i18n.t("table-tool-min-length", "Shortest path (mm)"),
        _ => i18n.t("table-radius", "Bend radius (mm or of t)"),
    }
}

/// The kinds of a rule: its name in the JSON, the label.
fn kinds(i18n: &I18n) -> [(&'static str, &str); 2] {
    [("sheet", i18n.t("table-kind-sheet", "Sheet")), ("part", i18n.t("table-kind-part", "Part"))]
}

/// What the column of `key` shows of element `e`.
fn cell_text(key: &str, e: &Json, i18n: &I18n) -> String {
    match &e[key] {
        Json::String(s) if key == "kind" => kinds(i18n).iter().find(|(k, _)| k == s).map_or(s.clone(), |(_, label)| (*label).to_string()),
        Json::String(s) => s.clone(),
        v => v.as_f64().map(number).unwrap_or_default(),
    }
}

/// The library's records (`elements`, in library order) as a table: a header, a row for each and
/// a last, empty row for a new one, which shows what was typed in it so far (`pending`).
pub fn records(rec: &Records, elements: &[Json], pending: &Pending, i18n: &I18n) -> Table {
    let mut t = Table::new(rec.widths.to_vec(), elements.len() + 2);
    for (c, key) in rec.keys.iter().enumerate() {
        t.set(0, c, header(key, i18n));
        for (k, e) in elements.iter().enumerate() {
            t.set(k + 1, c, cell_text(key, e, i18n));
        }
    }
    show_pending(&mut t, pending, rec.keys.len());
    t
}

/// The cells of a records table that can be edited: all but the header's.
pub fn editable_records(r: usize, _: usize) -> bool {
    r >= 1
}

/// Field `key` of a record as typed: its value, none for an emptied one (the key is dropped), or
/// why not. The name is needed; the density and the thickness are numbers above zero (a comma
/// will do), the radius, corner gap and relief's Ø a number or a formula of `t`, the K-factor
/// 0 to 1, the kind Sheet or Part.
fn field_value(rec: &Records, key: &str, text: &str, i18n: &I18n) -> Result<Option<Json>, String> {
    let text = text.trim();
    match key {
        "name" if text.is_empty() && rec.is_tool() => {
            Err(i18n.t("table-tool-nameless", "A tool needs a name. To remove a row: select it whole and press Delete").to_string())
        }
        "name" if text.is_empty() && rec.is_rule() => {
            Err(i18n.t("table-rule-nameless", "A rule needs a name. To remove a row: select it whole and press Delete").to_string())
        }
        "name" if text.is_empty() => {
            Err(i18n.t("table-material-nameless", "A material needs a name. To remove a row: select it whole and press Delete").to_string())
        }
        "diameter" | "depth" | "shoulder" | "min_length" if !text.is_empty() => match text.replace(',', ".").parse::<f64>() {
            Ok(d) if d.is_finite() && (d > 0.0 || (d == 0.0 && key == "min_length")) => Ok(Some(json!(d))),
            _ => Err(i18n.t("table-tool-number", "A tool's sizes are numbers above zero, in mm").to_string()),
        },
        "density" | "thickness" if !text.is_empty() => match text.replace(',', ".").parse::<f64>() {
            Ok(d) if d.is_finite() && d > 0.0 => Ok(Some(json!(d))),
            _ if key == "density" => Err(i18n.t("table-material-density", "The density is a number above zero, in kg/m³").to_string()),
            _ => Err(i18n.t("table-rule-thickness", "The thickness is a number above zero, in mm").to_string()),
        },
        "radius" | "corner_gap" | "relief_diameter" | "bend_relief_width" | "bend_relief_depth" | "kerf" if !text.is_empty() => {
            let v = value_of(text);
            match datum_model::library::of_thickness(&v, 1.0) {
                Ok(r) if r > 0.0 || (r == 0.0 && matches!(key, "radius" | "corner_gap")) => Ok(Some(v)),
                _ if key == "corner_gap" => Err(i18n
                    .t("table-rule-corner-gap", "The corner gap is a number in mm, not below zero, or a formula of the thickness t")
                    .to_string()),
                _ if key == "kerf" => {
                    Err(i18n.t("table-rule-kerf", "The cut's width is a number in mm above zero, or a formula of the thickness t").to_string())
                }
                _ if key == "relief_diameter" => {
                    Err(i18n.t("table-rule-relief", "The relief's Ø is a number in mm above zero, or a formula of the thickness t").to_string())
                }
                _ if key != "radius" => Err(i18n
                    .t("table-rule-bend-relief", "A bend relief's width and depth are numbers in mm above zero, or formulas of the thickness t")
                    .to_string()),
                _ => Err(radius_wanted(i18n)),
            }
        }
        "k_factor" if !text.is_empty() => match text.replace(',', ".").parse::<f64>() {
            Ok(k) if (0.0..=1.0).contains(&k) => Ok(Some(json!(k))),
            _ => Err(i18n.t("table-rule-k-factor", "The K-factor is a number from 0 to 1").to_string()),
        },
        "kind" if !text.is_empty() => {
            let lower = text.to_lowercase();
            match kinds(i18n).iter().find(|(k, label)| lower == *k || lower == label.to_lowercase()) {
                Some((k, _)) => Ok(Some(json!(k))),
                None => Err(i18n.t("table-rule-kind", "The kind is Sheet or Part").to_string()),
            }
        }
        _ => Ok((!text.is_empty()).then(|| json!(text))),
    }
}

/// What a sheet rule's bend radius must be.
fn radius_wanted(i18n: &I18n) -> String {
    i18n.t("table-rule-radius", "The bend radius is a number in mm above zero, or a formula of the thickness t").to_string()
}

/// The record `e` as a whole: a rule has a kind and a part's has no sheet fields;
/// the library's own check has the last word.
fn check_record(rec: &Records, e: &Json, i18n: &I18n) -> Result<(), String> {
    if rec.is_rule() {
        match e["kind"].as_str() {
            None => return Err(i18n.t("table-rule-kind", "The kind is Sheet or Part").to_string()),
            Some("part") if datum_model::library::SHEET_FIELDS.iter().any(|k| !e[*k].is_null()) => {
                return Err(i18n.t("table-rule-part", "A part's rule has no thickness, bend radius or other sheet fields").to_string());
            }
            Some("sheet") if e["thickness"].is_null() => {
                return Err(i18n.t("table-rule-thickness", "The thickness is a number above zero, in mm").to_string());
            }
            Some("sheet")
                if !datum_model::library::of_thickness(&e["radius"], e["thickness"].as_f64().unwrap_or_default()).is_ok_and(|r| r > 0.0) =>
            {
                return Err(radius_wanted(i18n));
            }
            _ => {}
        }
    }
    datum_model::library::check(rec.level, e)
}

/// Sets `key` of record `e` to `v`, or drops it.
fn set_field(e: &mut Json, key: &str, v: Option<Json>) {
    if let Some(o) = e.as_object_mut() {
        match v {
            Some(v) => o.insert(key.into(), v),
            None => o.remove(key),
        };
    }
}

fn put_library(level: &str, element: Json, was: Option<&str>) -> Request {
    let mut params = json!({"level": level, "element": element});
    if let Some(was) = was {
        params["was"] = json!(was);
    }
    Request::Command("put_library", params)
}

/// What the edits do: `put_library` of the record with the changed fields (one request for a
/// row), and of a new record once its row has a name; it starts from `base`. The new row's cells
/// wait in `pending`, the first new row's, until then. The second is the last error: an emptied
/// name, a bad field, a name taken, a record the library would refuse; what is refused is not sent.
pub fn record_requests(
    rec: &Records,
    elements: &[Json],
    base: &Json,
    pending: &mut Pending,
    edits: &[Edit],
    i18n: &I18n,
) -> (Vec<Request>, Option<String>) {
    let first_new = elements.len() + 1;
    let taken = |name: &str| {
        if rec.is_tool() {
            i18n.f("table-tool-taken", "`{ $name }` is a tool already", &[("name", name)])
        } else if rec.is_rule() {
            i18n.f("table-rule-taken", "`{ $name }` is a rule already", &[("name", name)])
        } else {
            i18n.f("table-material-taken", "`{ $name }` is a material already", &[("name", name)])
        }
    };
    let cell = |e: &Json, c: usize| cell_text(rec.keys[c], e, i18n);
    let mut names: Vec<String> = elements.iter().map(|e| cell(e, 0)).collect();
    let mut changed: BTreeMap<usize, Json> = BTreeMap::new();
    let mut error = None;
    for (r, c, text) in edits.iter().filter(|(_, c, _)| *c < rec.keys.len()) {
        let Some(k) = r.checked_sub(1).filter(|&k| k < elements.len()) else { continue };
        if cell(changed.get(&k).unwrap_or(&elements[k]), *c) == text.trim() {
            continue;
        }
        match field_value(rec, rec.keys[*c], text, i18n) {
            Err(why) => error = Some(why),
            Ok(_) if *c == 0 && names.iter().enumerate().any(|(j, n)| j != k && n == text.trim()) => error = Some(taken(text.trim())),
            Ok(v) => {
                if *c == 0 {
                    names[k] = text.trim().to_string();
                }
                set_field(changed.entry(k).or_insert_with(|| elements[k].clone()), rec.keys[*c], v);
            }
        }
    }
    let mut sent = Vec::new();
    for (k, e) in changed {
        match check_record(rec, &e, i18n) {
            Ok(()) => sent.push(put_library(rec.level, e, Some(&cell(&elements[k], 0)))),
            Err(why) => error = Some(why),
        }
    }
    let (added, why) = finish_new_rows(new_rows(pending, first_new, rec.keys.len(), edits), first_new, pending, &mut names, taken, |row| {
        let mut element = base.clone();
        set_field(&mut element, "name", Some(json!(row[0])));
        for (key, text) in rec.keys.iter().zip(row).skip(1) {
            set_field(&mut element, key, field_value(rec, key, text, i18n)?);
        }
        check_record(rec, &element, i18n)?;
        Ok(put_library(rec.level, element, None))
    });
    sent.extend(added);
    (sent, why.or(error))
}

/// The commands removing the records in `rows` of the table.
pub fn remove_record_requests(rec: &Records, elements: &[Json], rows: &[usize]) -> Vec<Request> {
    rows.iter()
        .filter_map(|r| elements.get(r.checked_sub(1)?))
        .map(|e| Request::Command("remove_library", json!({"level": rec.level, "name": e["name"]})))
        .collect()
}

/// The columns of the presets table: the name, then one for each parameter, in millimetres.
const PRESET_NAME_WIDTH: f64 = 35.0;
const PRESET_VALUE_WIDTH: f64 = 25.0;

/// The names of the presets of `element`, in their order, and of its parameters.
fn preset_names(element: &Json) -> (Vec<String>, Vec<String>) {
    let presets = element["presets"].as_object().map(|m| m.keys().cloned().collect()).unwrap_or_default();
    (presets, datum_model::library::parameter_names(element).unwrap_or_default())
}

/// The presets of library `element` as a table: a header of the parameters, the element's own
/// values, a row for each preset (an empty cell is the element's own value) and a last, empty
/// row for a new one, which shows what was typed in it so far (`pending`).
pub fn presets(element: &Json, pending: &Pending, i18n: &I18n) -> Table {
    let (presets, names) = preset_names(element);
    let mut t = Table::new(std::iter::once(PRESET_NAME_WIDTH).chain(names.iter().map(|_| PRESET_VALUE_WIDTH)).collect(), presets.len() + 3);
    t.set(0, 0, i18n.t("table-preset", "Preset"));
    t.set(1, 0, i18n.t("table-own", "Own values"));
    for (c, name) in names.iter().enumerate() {
        t.set(0, c + 1, name.as_str());
        t.set(1, c + 1, own_text(element, name));
    }
    for (k, preset) in presets.iter().enumerate() {
        t.set(k + 2, 0, preset.as_str());
        for (c, name) in names.iter().enumerate() {
            t.set(k + 2, c + 1, crate::dims::text_of(&element["presets"][preset][name]));
        }
    }
    show_pending(&mut t, pending, names.len() + 1);
    t
}

/// Parameter `name`'s own value as its cell shows it: a number short (D177), a formula as it is.
fn own_text(element: &Json, name: &str) -> String {
    let p = element["parameters"].as_array().and_then(|l| l.iter().find(|p| p["name"] == name));
    p.map(|p| p["value"].as_f64().map_or_else(|| crate::dims::text_of(&p["value"]), number)).unwrap_or_default()
}

/// The cells of a presets table that can be edited: all but the header's and the name of the
/// own values' row.
pub fn editable_presets(r: usize, c: usize) -> bool {
    r >= 2 || (r == 1 && c > 0)
}

/// Applies the edits to the presets of `element`: an own value changed (one emptied or as shown
/// is kept), a value set or, emptied, left to the element's own, a preset renamed, and a new one
/// added once its row has a name (the new row's cells wait in `pending` until then). Returns the
/// last error: a name emptied or taken.
pub fn preset_edits(element: &mut Json, pending: &mut Pending, edits: &[Edit], i18n: &I18n) -> Option<String> {
    let (mut presets, names) = preset_names(element);
    let (columns, first_new) = (names.len() + 1, presets.len() + 2);
    let mut error = None;
    for (_, c, text) in edits.iter().filter(|(r, c, _)| *r == 1 && (1..columns).contains(c)) {
        let name = &names[c - 1];
        if text.trim().is_empty() || text.trim() == own_text(element, name) {
            continue;
        }
        let p = element["parameters"].as_array_mut().and_then(|l| l.iter_mut().find(|p| p["name"] == name.as_str()));
        if let Some(p) = p {
            p["value"] = value_of(text);
        }
    }
    for (r, c, text) in edits.iter().filter(|(r, c, _)| (2..first_new).contains(r) && *c < columns) {
        let preset = presets[r - 2].clone();
        if *c > 0 {
            let Some(values) = element["presets"][&preset].as_object_mut() else { continue };
            if text.trim().is_empty() {
                values.remove(&names[c - 1]);
            } else {
                values.insert(names[c - 1].clone(), value_of(text));
            }
            continue;
        }
        let to = text.trim();
        if to == preset {
            continue;
        }
        if to.is_empty() {
            error = Some(i18n.t("table-preset-nameless", "A preset needs a name").to_string());
        } else if presets.iter().any(|p| p == to) {
            error = Some(i18n.f("table-preset-taken", "`{ $name }` is a preset already", &[("name", to)]));
        } else if let Some(values) = element["presets"].as_object_mut().and_then(|m| m.remove(&preset)) {
            element["presets"][to] = values;
            presets[r - 2] = to.to_string();
        }
    }
    let (added, why) = finish_new_rows(
        new_rows(pending, first_new, columns, edits),
        first_new,
        pending,
        &mut presets,
        |name| i18n.f("table-preset-taken", "`{ $name }` is a preset already", &[("name", name)]),
        |row| {
            let values =
                names.iter().zip(&row[1..]).filter(|(_, text)| !text.trim().is_empty()).map(|(n, text)| (n.clone(), value_of(text))).collect();
            Ok((row[0].clone(), Json::Object(values)))
        },
    );
    for (name, values) in added {
        element["presets"][name] = values;
    }
    why.or(error)
}

/// Removes the presets in `rows` of the table; the element keeps no `presets` once it has none.
pub fn remove_presets(element: &mut Json, rows: &[usize]) {
    let (presets, _) = preset_names(element);
    for preset in rows.iter().filter_map(|r| presets.get(r.checked_sub(2)?)) {
        element["presets"].as_object_mut().map(|m| m.remove(preset));
    }
    if element["presets"].as_object().is_some_and(|m| m.is_empty())
        && let Some(o) = element.as_object_mut()
    {
        o.remove("presets");
    }
}

/// The window's settings as they stand (D376), for [`settings`].
pub struct SettingsState<'a> {
    /// The interface language's code, or `system`.
    pub language: &'a str,
    /// The theme's word, as `settings.json` writes it: `system`, `light` or `dark`.
    pub theme: &'a str,
    pub table_zoom: f32,
    pub ui_font: Option<&'a str>,
    pub ui_font_size: f32,
    pub default_view_mm: f64,
    pub fillet_presets: &'a [f64],
    pub chamfer_presets: &'a [crate::presets::ChamferPreset],
    /// The settings file; none: there is none yet.
    pub file: Option<&'a std::path::Path>,
}

/// The four columns of the settings table, in millimetres.
const SETTINGS_WIDTHS: [f64; 4] = [45.0, 75.0, 28.0, 55.0];

/// Where an action's key works, as its word.
fn context_word(context: Context, i18n: &I18n) -> &str {
    match context {
        Context::Anywhere => i18n.t("settings-where-anywhere", "Anywhere"),
        Context::Model => i18n.t("settings-where-model", "Model"),
        Context::Sketch => i18n.t("settings-where-sketch", "Sketch"),
    }
}

/// The tab of the settings window whose table is built (D377).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SettingsSection {
    /// The actions and the keys in force.
    #[default]
    Keys,
    /// The interface's own settings and the settings file.
    Interface,
    /// The drawing standard editor.
    Drawings,
}

/// The header both settings tables share.
fn settings_header(t: &mut Table, i18n: &I18n) {
    t.set(0, 0, i18n.t("settings-col-action", "Action"));
    t.set(0, 1, i18n.t("settings-col-key", "Key"));
    t.set(0, 2, i18n.t("settings-col-where", "Where"));
    t.set(0, 3, i18n.t("settings-col-name", "Name in file"));
}

/// The window's settings (`keys`, `cur`) as the table of `section` (D376, D377): the actions and
/// their keys, or the interface's own settings and the settings file. The values can be edited
/// ([`editable_settings`]); what an edit does is [`settings_edits`].
pub fn settings(ctx: &egui::Context, keys: &Keys, cur: &SettingsState, section: SettingsSection, i18n: &I18n) -> Table {
    match section {
        SettingsSection::Keys => settings_keys(ctx, keys, i18n),
        SettingsSection::Interface => settings_interface(cur, i18n),
        SettingsSection::Drawings => unreachable!("the drawing standard editor has no settings table"),
    }
}

/// A row per action (its label, the key in force, where it works, its name in the file).
fn settings_keys(ctx: &egui::Context, keys: &Keys, i18n: &I18n) -> Table {
    let mut t = Table::new(SETTINGS_WIDTHS.to_vec(), ACTIONS.len() + 1);
    settings_header(&mut t, i18n);
    for (k, a) in ACTIONS.iter().enumerate() {
        let (r, key) = (k + 1, keys.get(a.act));
        t.set(r, 0, i18n.label(a.act));
        t.set(r, 1, key.map(|k| ctx.format_shortcut(k)).unwrap_or_default());
        t.set(r, 2, context_word(a.context, i18n));
        t.set(r, 3, a.name);
    }
    t
}

/// A row for each of the interface's own settings, and the settings file.
fn settings_interface(cur: &SettingsState, i18n: &I18n) -> Table {
    let mut t = Table::new(SETTINGS_WIDTHS.to_vec(), 10);
    settings_header(&mut t, i18n);
    let fillet: Vec<String> = cur.fillet_presets.iter().map(|r| crate::settings::point(*r)).collect();
    let chamfer: Vec<String> = cur
        .chamfer_presets
        .iter()
        .map(|(a, b)| match b {
            Some(b) => format!("{}x{}", crate::settings::point(*a), b.label()),
            None => crate::settings::point(*a),
        })
        .collect();
    let rows = [
        (i18n.t("settings-language", "Language"), cur.language.to_string(), "language"),
        (i18n.t("settings-theme", "Theme"), cur.theme.to_string(), "theme"),
        (i18n.t("settings-zoom", "Table zoom"), crate::settings::point(f64::from(cur.table_zoom)), "table.zoom"),
        (i18n.t("settings-fillet-presets", "Fillet presets"), fillet.join(", "), "fillet_presets"),
        (i18n.t("settings-chamfer-presets", "Chamfer presets"), chamfer.join(", "), "chamfer_presets"),
        (i18n.t("settings-ui-font", "Interface font"), cur.ui_font.unwrap_or("auto").to_string(), "ui.font"),
        (i18n.t("settings-ui-font-size", "Interface font size"), crate::settings::point(f64::from(cur.ui_font_size)), "ui.font_size"),
        (i18n.t("settings-default-view-mm", "Default view span, mm"), crate::settings::point(cur.default_view_mm), "ui.default_view_mm"),
    ];
    for (k, (label, value, name)) in rows.into_iter().enumerate() {
        let r = 1 + k;
        t.set(r, 0, label);
        t.set(r, 1, value);
        t.set(r, 3, name);
    }
    let file = 9;
    t.set(file, 0, i18n.t("settings-file", "File"));
    t.set(
        file,
        1,
        cur.file.map_or_else(|| i18n.t("settings-no-file", "no file yet, one is made at the first edit").to_string(), |p| p.display().to_string()),
    );
    t
}

/// The cells of the settings table that can be edited (D376): the value column of the actions on
/// the keys tab and of the interface's own rows, not the header's, not the file's.
pub fn editable_settings(section: SettingsSection, row: usize, column: usize) -> bool {
    column == 1
        && match section {
            SettingsSection::Keys => (1..=ACTIONS.len()).contains(&row),
            SettingsSection::Interface => (1..=8).contains(&row),
            SettingsSection::Drawings => false,
        }
}

/// An edit of the settings table that stands: what the window applies and writes into the file.
#[derive(Debug, PartialEq)]
pub enum Change {
    Key(Act, Option<KeyboardShortcut>),
    Language(String),
    Theme(String),
    Zoom(f32),
    Fillet(Vec<f64>),
    Chamfer(Vec<crate::presets::ChamferPreset>),
    UiFont(Option<String>),
    UiFontSize(f32),
    DefaultViewMm(f64),
}

/// The numbers of a settings cell's list, a comma apart: each with a point, as the file writes
/// them (D376). None in a list is an empty list; a bad entry says which.
fn numbers(text: &str) -> Result<Vec<f64>, usize> {
    if text.is_empty() {
        return Ok(Vec::new());
    }
    text.split(',').map(str::trim).enumerate().map(|(i, part)| part.parse::<f64>().ok().filter(|v| v.is_finite() && *v > 0.0).ok_or(i)).collect()
}

/// A chamfer size of a settings cell: a number, or a pair `2x4` (D376).
fn chamfer_pair(part: &str) -> Option<crate::presets::ChamferPreset> {
    use crate::presets::{Dimension, positive};
    match part.split_once(['x', 'X', '\u{00d7}']) {
        Some((a, b)) => Some((positive(a)?, Some(Dimension::parse(b)?))),
        None => Some((positive(part)?, None)),
    }
}

/// The chamfer sizes of a settings cell's list: a number, or a pair `2x4` (D376).
fn chamfer_sizes(text: &str) -> Result<Vec<crate::presets::ChamferPreset>, usize> {
    if text.is_empty() {
        return Ok(Vec::new());
    }
    text.split(',').enumerate().map(|(i, part)| chamfer_pair(part).ok_or(i)).collect()
}

/// What the edits do (D376, D377): a change for each cell that stands, and the last error: a key,
/// a word, a number or a list the settings file cannot take. An edit of an unchanged value changes
/// nothing; only the value column of the section's table is read. The edits come in that table's
/// rows.
pub fn settings_edits(section: SettingsSection, keys: &Keys, cur: &SettingsState, edits: &[Edit], i18n: &I18n) -> (Vec<Change>, Option<String>) {
    use crate::settings::{DEFAULT_VIEW_PROBLEM, THEME_PROBLEM, UI_FONT_SIZE_PROBLEM, ZOOM_PROBLEM};
    let mut changes = Vec::new();
    let mut error = None;
    for (row, column, text) in edits {
        if *column != 1 {
            continue;
        }
        let text = text.trim();
        let change = match section {
            SettingsSection::Drawings => continue,
            SettingsSection::Keys => {
                let Some(act) = row.checked_sub(1).and_then(|k| ACTIONS.get(k)).map(|a| a.act) else { continue };
                let key = if text.is_empty() || text == "\u{2014}" {
                    None
                } else {
                    match crate::settings::shortcut(text) {
                        Some(key) => Some(key),
                        None => {
                            error = Some(crate::settings::key_problem(text));
                            continue;
                        }
                    }
                };
                (keys.get(act) != key.as_ref()).then_some(Change::Key(act, key))
            }
            SettingsSection::Interface => match *row {
                1 => match crate::i18n::known(text) {
                    true => (cur.language != text).then(|| Change::Language(text.to_string())),
                    false => {
                        error = Some(crate::settings::language_problem());
                        None
                    }
                },
                2 => match crate::settings::theme(text) {
                    Some(pref) => (crate::settings::word(pref) != cur.theme).then(|| Change::Theme(text.to_string())),
                    None => {
                        error = Some(THEME_PROBLEM.to_string());
                        None
                    }
                },
                3 => {
                    let zoom = text.replace(',', ".").parse::<f64>().ok().filter(|z| z.is_finite() && (0.5..=4.0).contains(z));
                    match zoom {
                        Some(z) => ((z as f32) != cur.table_zoom).then_some(Change::Zoom(z as f32)),
                        None => {
                            error = Some(ZOOM_PROBLEM.to_string());
                            None
                        }
                    }
                }
                4 => match numbers(text) {
                    Ok(v) => {
                        let v = crate::settings::sorted_fillet(v);
                        (v != cur.fillet_presets).then_some(Change::Fillet(v))
                    }
                    Err(i) => {
                        error = Some(crate::settings::fillet_problem(i));
                        None
                    }
                },
                5 => match chamfer_sizes(text) {
                    Ok(v) => {
                        let v = crate::settings::sorted_chamfer(v);
                        (v != cur.chamfer_presets).then_some(Change::Chamfer(v))
                    }
                    Err(i) => {
                        error = Some(crate::presets::chamfer_error(i18n, i));
                        None
                    }
                },
                6 => {
                    if text.is_empty() || text == "auto" {
                        cur.ui_font.is_some().then_some(Change::UiFont(None))
                    } else {
                        let available = crate::fonts::available_ui_fonts();
                        if !available.is_empty() && !available.iter().any(|f| f == text) {
                            error = Some(format!("`{text}` not found in fonts/"));
                            None
                        } else {
                            (cur.ui_font != Some(text)).then(|| Change::UiFont(Some(text.to_string())))
                        }
                    }
                }
                7 => {
                    let size = text.replace(',', ".").parse::<f64>().ok().filter(|s| s.is_finite() && (10.0..=28.0).contains(s));
                    match size {
                        Some(s) => ((s as f32) != cur.ui_font_size).then_some(Change::UiFontSize(s as f32)),
                        None => {
                            error = Some(UI_FONT_SIZE_PROBLEM.to_string());
                            None
                        }
                    }
                }
                8 => {
                    let view_mm = text.replace(',', ".").parse::<f64>().ok().filter(|v| v.is_finite() && (1.0..=1_000_000.0).contains(v));
                    match view_mm {
                        Some(v) => (v != cur.default_view_mm).then_some(Change::DefaultViewMm(v)),
                        None => {
                            error = Some(DEFAULT_VIEW_PROBLEM.to_string());
                            None
                        }
                    }
                }
                _ => continue,
            },
        };
        if let Some(change) = change {
            changes.push(change);
        }
    }
    (changes, error)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use egui_kittest::kittest::Queryable;

    fn inspect() -> Json {
        json!({"parameters": {
            "a": {"definition": 5.0, "value": 5.0},
            "b": {"definition": "a * 2", "value": 10.0},
            "c": {"definition": "zz", "error": "unknown `zz`"},
        }})
    }

    /// The settings the table tests start from.
    fn state() -> SettingsState<'static> {
        SettingsState {
            language: "ru",
            theme: "dark",
            table_zoom: 1.5,
            ui_font: None,
            ui_font_size: 14.0,
            default_view_mm: 100.0,
            fillet_presets: &[2.0, 5.0],
            chamfer_presets: &[(2.0, None), (2.0, Some(crate::presets::Dimension::Length(4.0)))],
            file: None,
        }
    }

    fn set(name: &str, v: Json) -> Request {
        Request::SetParameter(name.into(), v)
    }

    fn same(got: &[Request], want: &[Request]) {
        assert_eq!(format!("{got:?}"), format!("{want:?}"));
    }

    fn requests(edits: &[(usize, usize, &str)], pending: &mut Pending) -> (Vec<Request>, Option<String>) {
        let edits: Vec<Edit> = edits.iter().map(|&(r, c, t)| (r, c, t.to_string())).collect();
        parameter_requests(&inspect(), pending, &edits, &I18n::default())
    }

    fn text(t: &str) -> Piece {
        Piece::Text(t.into())
    }

    fn fraction(over: &str, under: &str) -> Piece {
        Piece::Fraction { over: over.into(), under: under.into() }
    }

    fn plate() -> Json {
        json!({"name": "Plate", "parameters": [{"name": "w", "value": 100}, {"name": "h", "value": "w / 2"}],
               "presets": {"big": {"w": 200.0}, "small": {"w": 50.0, "h": 20.0}}})
    }

    fn preset_run(element: &mut Json, pending: &mut Pending, edits: &[(usize, usize, &str)]) -> Option<String> {
        let edits: Vec<Edit> = edits.iter().map(|&(r, c, t)| (r, c, t.to_string())).collect();
        preset_edits(element, pending, &edits, &I18n::default())
    }

    #[test]
    fn the_presets_are_a_table() {
        let pending = vec!["mid".to_string(), "70".to_string()];
        let t = presets(&plate(), &pending, &I18n::default());
        let row = |r: usize| (0..3).map(|c| t.cell(r, c).to_string()).collect::<Vec<_>>();
        assert_eq!(t.rows().len(), 5);
        assert_eq!(row(0), ["Preset", "w", "h"]);
        assert_eq!(row(1), ["Own values", "100", "w / 2"]);
        let mut e = plate();
        e["parameters"][0]["value"] = json!(1.843658);
        assert_eq!(presets(&e, &pending, &I18n::default()).cell(1, 1), "1.844", "short, as measured");
        assert_eq!(row(2), ["big", "200", ""]);
        assert_eq!(row(3), ["small", "50", "20"]);
        assert_eq!(row(4), ["mid", "70", ""]);
        assert!(!editable_presets(1, 0) && !editable_presets(0, 1) && editable_presets(1, 1) && editable_presets(2, 0) && editable_presets(4, 2));
    }

    /// The settings tables (D376, D377): a row per action with the key in force, where it works
    /// and its name in the file; the interface's settings and the file in their own table.
    #[test]
    fn the_settings_are_a_table() {
        use crate::actions::ACTIONS;
        use crate::actions::Act;
        let ctx = egui::Context::default();
        let keys = Keys::default();
        let state = SettingsState {
            language: "ru",
            theme: "dark",
            table_zoom: 1.5,
            ui_font: None,
            ui_font_size: 14.0,
            default_view_mm: 100.0,
            fillet_presets: &[2.0, 5.0],
            chamfer_presets: &[(2.0, None), (2.0, Some(crate::presets::Dimension::Length(4.0)))],
            file: None,
        };
        let row = |t: &Table, r: usize| (0..4).map(|c| t.cell(r, c).to_string()).collect::<Vec<_>>();
        let keys_tab = settings(&ctx, &keys, &state, SettingsSection::Keys, &I18n::default());
        assert_eq!(keys_tab.rows().len(), ACTIONS.len() + 1);
        assert_eq!(row(&keys_tab, 0), ["Action", "Key", "Where", "Name in file"]);
        let save = ACTIONS.iter().position(|a| a.act == Act::Save).unwrap() + 1;
        assert_eq!(row(&keys_tab, save), ["Save", "Ctrl+S", "Anywhere", "file.save"]);
        let exit = ACTIONS.iter().position(|a| a.act == Act::Exit).unwrap() + 1;
        assert_eq!(row(&keys_tab, exit)[1], "", "no key in force");
        assert_eq!(row(&keys_tab, exit)[3], "file.exit");
        assert!(editable_settings(SettingsSection::Keys, 1, 1) && editable_settings(SettingsSection::Keys, ACTIONS.len(), 1));
        assert!(!editable_settings(SettingsSection::Keys, 0, 1) && !editable_settings(SettingsSection::Keys, save, 0));
        let interface = settings(&ctx, &keys, &state, SettingsSection::Interface, &I18n::default());
        assert_eq!(interface.rows().len(), 10);
        assert_eq!(row(&interface, 0), ["Action", "Key", "Where", "Name in file"]);
        assert_eq!(row(&interface, 1), ["Language", "ru", "", "language"]);
        assert_eq!(row(&interface, 2), ["Theme", "dark", "", "theme"]);
        assert_eq!(row(&interface, 3), ["Table zoom", "1.5", "", "table.zoom"]);
        assert_eq!(row(&interface, 4), ["Fillet presets", "2, 5", "", "fillet_presets"]);
        assert_eq!(row(&interface, 5), ["Chamfer presets", "2, 2x4", "", "chamfer_presets"]);
        assert_eq!(row(&interface, 6), ["Interface font", "auto", "", "ui.font"]);
        assert_eq!(row(&interface, 7), ["Interface font size", "14", "", "ui.font_size"]);
        assert_eq!(row(&interface, 8), ["Default view span, mm", "100", "", "ui.default_view_mm"]);
        assert_eq!(row(&interface, 9), ["File", "no file yet, one is made at the first edit", "", ""]);
        assert!(editable_settings(SettingsSection::Interface, 1, 1) && editable_settings(SettingsSection::Interface, 8, 1));
        assert!(!editable_settings(SettingsSection::Interface, 9, 1), "the file's row is not edited");
        let file = std::path::Path::new("/tmp/settings.json");
        let state = SettingsState { file: Some(file), ..state };
        assert_eq!(settings(&ctx, &keys, &state, SettingsSection::Interface, &I18n::default()).cell(9, 1), "/tmp/settings.json");
    }

    /// The search filters the rows of its own tab only (D377): an action's name is not in the
    /// interface's table and the other way round.
    #[test]
    fn the_settings_search_keeps_each_tab_s_rows() {
        let ctx = egui::Context::default();
        let keys = Keys::default();
        let keys_tab = settings(&ctx, &keys, &state(), SettingsSection::Keys, &I18n::default());
        let interface = settings(&ctx, &keys, &state(), SettingsSection::Interface, &I18n::default());
        assert_eq!(row_map(&keys_tab, "Language"), [0], "an interface word finds no action");
        assert_eq!(row_map(&interface, "Language").len(), 2, "the header and the language's row");
        assert_eq!(row_map(&interface, "Save"), [0], "an action's name finds no interface row");
        let save = ACTIONS.iter().position(|a| a.act == Act::Save).unwrap() + 1;
        assert!(row_map(&keys_tab, "Save").contains(&save), "the action's own row");
    }

    /// The settings table's edits (D376, D377): the value column only; a key, a word, a number or
    /// a list the file cannot take changes nothing and says why.
    #[test]
    fn the_settings_table_takes_only_what_the_file_takes() {
        let keys = Keys::default();
        let save = ACTIONS.iter().position(|a| a.act == Act::Save).unwrap() + 1;
        let run = |section: SettingsSection, edits: &[(usize, usize, &str)]| {
            let edits: Vec<Edit> = edits.iter().map(|&(r, c, t)| (r, c, t.to_string())).collect();
            settings_edits(section, &keys, &state(), &edits, &I18n::default())
        };
        let ctrl_shift_z = KeyboardShortcut::new(Modifiers::COMMAND | Modifiers::SHIFT, Key::Z);
        assert_eq!(run(SettingsSection::Keys, &[(save, 1, "Ctrl+Shift+Z")]).0, [Change::Key(Act::Save, Some(ctrl_shift_z))]);
        assert_eq!(run(SettingsSection::Keys, &[(save, 1, "\u{2014}")]).0, [Change::Key(Act::Save, None)], "an em dash takes the key off");
        assert_eq!(run(SettingsSection::Keys, &[(save, 1, " ")]).0, [Change::Key(Act::Save, None)], "an empty cell too");
        assert_eq!(run(SettingsSection::Keys, &[(save, 1, "Ctrl+S")]).0, [], "the default as it is changes nothing");
        let (changes, error) = run(SettingsSection::Keys, &[(save, 1, "Hyper+Q")]);
        assert!(changes.is_empty() && error.unwrap().contains("is not a key"));
        assert_eq!(run(SettingsSection::Keys, &[(save, 0, "x"), (0, 1, "x")]).0, [], "only the value column of the action rows");
        assert_eq!(run(SettingsSection::Interface, &[(9, 1, "x")]).0, [], "the file's row is not edited");
        assert_eq!(run(SettingsSection::Interface, &[(7, 1, "16")]).0, [Change::UiFontSize(16.0)]);
        assert!(run(SettingsSection::Interface, &[(7, 1, "50")]).1.unwrap().contains("10 to 28"));
        assert_eq!(run(SettingsSection::Interface, &[(8, 1, "5000")]).0, [Change::DefaultViewMm(5000.0)]);
        assert!(run(SettingsSection::Interface, &[(8, 1, "0")]).1.unwrap().contains("1 to 1000000"));
        let interface = SettingsSection::Interface;
        assert_eq!(run(interface, &[(1, 1, "en")]).0, [Change::Language("en".into())]);
        assert!(run(interface, &[(1, 1, "klingon")]).1.unwrap().contains("`language`: one of"));
        assert_eq!(run(interface, &[(2, 1, "light")]).0, [Change::Theme("light".into())]);
        assert_eq!(run(interface, &[(2, 1, "dark")]).0, [], "the theme it has changes nothing");
        assert!(run(interface, &[(2, 1, "blue")]).1.unwrap().contains("`theme`: system, light or dark"));
        assert_eq!(run(interface, &[(3, 1, "2,5")]).0, [Change::Zoom(2.5)], "one cell: a comma is a point");
        assert_eq!(run(interface, &[(3, 1, "0.5")]).0, [Change::Zoom(0.5)]);
        assert_eq!(run(interface, &[(3, 1, "4")]).0, [Change::Zoom(4.0)]);
        assert!(run(interface, &[(3, 1, "4.5")]).1.unwrap().contains("0.5 to 4"));
        assert_eq!(run(interface, &[(4, 1, "3, 2.5")]).0, [Change::Fillet(vec![2.5, 3.0])], "a list, sorted");
        assert_eq!(run(interface, &[(4, 1, "")]).0, [Change::Fillet(Vec::new())], "none");
        assert!(run(interface, &[(4, 1, "2, big")]).1.unwrap().contains("positive numbers"));
        assert_eq!(run(interface, &[(5, 1, "2x30d, 2×30°")]).0, [Change::Chamfer(vec![(2., Some(crate::presets::Dimension::Angle(30.)))])]);
        assert_eq!(run(interface, &[(5, 1, "2x4, 3")]).0, [Change::Chamfer(vec![(2.0, Some(crate::presets::Dimension::Length(4.0))), (3.0, None)])]);
        assert!(run(interface, &[(5, 1, "2x")]).1.unwrap().contains("Chamfer 1"));
    }

    /// A cell too narrow for its text is cut off and says so; one that fits is not (D377).
    #[test]
    fn a_cell_too_narrow_is_cut_off() {
        let mut t = Table::new(vec![8.0, 40.0], 2);
        t.set(1, 0, "abcdefgh");
        t.set(1, 1, "ab");
        let lay = layout(&t);
        let width = |text: &str, height: f64| text.chars().count() as f64 * height * 0.5;
        let line = |at: (usize, usize)| {
            let text = t.cell(at.0, at.1);
            (pieces(text), place(&pieces(text), lay.cell(at.0, at.1).unwrap(), datum_table::TEXT, &width))
        };
        let laid = vec![(Vec::new(), Line::default()), (Vec::new(), Line::default()), line((1, 0)), line((1, 1))];
        assert!(cut_off(&t, &lay, &laid, (1, 0)), "eight characters do not fit eight millimetres");
        assert!(!cut_off(&t, &lay, &laid, (1, 1)), "two do");
    }

    /// A drag on a header edge widens its column, and the cursor says it can be dragged; the same
    /// editor keeps the width for its next window (D377).
    #[test]
    fn a_header_edge_resizes_its_column() {
        type State = (Editor, Table, Vec<Edit>);
        let mut t = Table::new(vec![30.0, 40.0], 2);
        t.set(0, 0, "Name");
        t.set(1, 0, "a");
        let lay = layout(&t);
        let state: State = (Editor::default(), t, Vec::new());
        let mut h = egui_kittest::Harness::builder().with_size([500.0, 300.0]).with_step_dt(1.0 / 60.0).build_ui_state(
            |ui, (editor, table, edits): &mut State| {
                edits.extend(editor.show(ui, table, &editable_records, 1.0, &I18n::default(), &Extra::default()).edits);
            },
            state,
        );
        h.run();
        let button = h.get_by_label("Fraction").rect();
        let origin = egui::pos2(button.min.x, button.max.y + h.ctx.style_of(h.ctx.theme()).spacing.item_spacing.y);
        let head = on_screen(origin, SCALE, lay.cell(0, 0).unwrap());
        let at = egui::pos2(head.right(), head.center().y);
        h.hover_at(at);
        h.step();
        h.run();
        let far = at + egui::vec2(40.0, 0.0);
        h.event(Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
        h.step();
        h.event(Event::PointerMoved(far));
        h.step();
        h.event(Event::PointerButton { pos: far, button: egui::PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
        h.step();
        h.run();
        assert_eq!(h.state().0.widths.get(&0).copied(), Some(38.0), "30 mm and 40 pixels at 5 pixels a millimetre");
        // The same editor, a window again: the width is still its.
        let editor = std::mem::take(&mut h.state_mut().0);
        assert_eq!(editor.widths.get(&0).copied(), Some(38.0));
    }

    /// A double click on a header edge gives the column its own width back (D377).
    #[test]
    fn a_header_edge_double_click_gives_the_width_back() {
        type State = (Editor, Table, Vec<Edit>);
        let mut t = Table::new(vec![30.0, 40.0], 2);
        t.set(0, 0, "Name");
        t.set(1, 0, "a");
        let mut shaped = t.clone();
        shaped.set_width(0, 50.0);
        let lay = layout(&shaped);
        let state: State = (Editor { widths: [(0, 50.0)].into_iter().collect(), ..Default::default() }, t, Vec::new());
        let mut h = egui_kittest::Harness::builder().with_size([500.0, 300.0]).with_step_dt(1.0 / 60.0).build_ui_state(
            |ui, (editor, table, edits): &mut State| {
                edits.extend(editor.show(ui, table, &editable_records, 1.0, &I18n::default(), &Extra::default()).edits);
            },
            state,
        );
        h.run();
        let button = h.get_by_label("Fraction").rect();
        let origin = egui::pos2(button.min.x, button.max.y + h.ctx.style_of(h.ctx.theme()).spacing.item_spacing.y);
        let head = on_screen(origin, SCALE, lay.cell(0, 0).unwrap());
        let at = egui::pos2(head.right(), head.center().y);
        h.hover_at(at);
        for pressed in [true, false, true, false] {
            h.event(Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
            h.step();
        }
        h.run();
        assert!(h.state().0.widths.is_empty(), "the column's own width is back");
    }

    /// A cell whose values are a fixed set offers them below it instead of a text field (D377): the
    /// click is an ordinary edit, a current value outside the set shows first, and other cells are
    /// typed into as before.
    #[test]
    fn a_choice_cell_offers_its_values() {
        type State = (Editor, Table, Vec<Edit>);
        let mut t = Table::new(vec![40.0, 40.0], 3);
        for (r, text) in [(0, "Name"), (1, "Theme"), (2, "Preset")] {
            t.set(r, 0, text);
        }
        t.set(1, 1, "light");
        t.set(2, 1, "2.5");
        let lay = layout(&t);
        let state: State = (Editor::default(), t, Vec::new());
        let mut h = egui_kittest::Harness::builder().with_size([500.0, 300.0]).with_step_dt(1.0 / 60.0).build_ui_state(
            |ui, (editor, table, edits): &mut State| {
                let choices = |r: usize, c: usize| -> Vec<String> {
                    if r == 1 && c == 1 { ["system", "light", "dark"].map(String::from).to_vec() } else { Vec::new() }
                };
                let extra = Extra { choices: Some(&choices), ..Default::default() };
                edits.extend(editor.show(ui, table, &|r, _| r >= 1, 1.0, &I18n::default(), &extra).edits);
            },
            state,
        );
        h.run();
        let button = h.get_by_label("Fraction").rect();
        let origin = egui::pos2(button.min.x, button.max.y + h.ctx.style_of(h.ctx.theme()).spacing.item_spacing.y);
        let centre = |at: (usize, usize)| on_screen(origin, SCALE, lay.cell(at.0, at.1).unwrap()).center();
        let double_click = |h: &mut egui_kittest::Harness<'_, State>, at| {
            h.hover_at(at);
            for pressed in [true, false, true, false] {
                h.event(Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
                h.step();
            }
            h.run();
        };
        // The theme's cell: a list, not a field.
        double_click(&mut h, centre((1, 1)));
        assert!(h.query_by_label("dark").is_some(), "the values are offered");
        assert!(h.query_by_label("light").is_some(), "the value in force too");
        h.get_by_label("dark").click();
        h.run();
        assert_eq!(h.state().2, [(1, 1, "dark".to_string())], "the pick is an ordinary edit");
        // A value outside the set still shows, first, so it is not lost.
        h.state_mut().1.set(1, 1, "klingon");
        for _ in 0..40 {
            h.step();
        }
        double_click(&mut h, centre((1, 1)));
        assert!(h.query_by_label("klingon").is_some(), "the value it has is shown");
        h.event(Event::Key { key: Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE });
        h.run();
        for _ in 0..40 {
            h.step();
        }
        assert!(h.state().0.choosing.is_none(), "Esc closes the list");
        // A cell with no set is typed into, as before.
        double_click(&mut h, centre((2, 1)));
        assert!(h.state().0.editing.is_some(), "the cell is typed into");
        h.event(Event::Text("0".into()));
        h.step();
        h.event(Event::Key { key: Key::Enter, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE });
        h.run();
        assert_eq!(h.state().2, [(1, 1, "dark".to_string()), (2, 1, "2.50".to_string())]);
    }

    /// An own value is the element's default: changed in its row, kept if emptied or entered as
    /// shown (the short form must not round it).
    #[test]
    fn an_own_value_is_changed_but_not_rounded() {
        let (mut e, mut pending) = (plate(), Pending::default());
        e["parameters"][0]["value"] = json!(1.843658);
        assert_eq!(preset_run(&mut e, &mut pending, &[(1, 1, "1.844"), (1, 2, " ")]), None);
        assert_eq!(e["parameters"], json!([{"name": "w", "value": 1.843658}, {"name": "h", "value": "w / 2"}]));
        preset_run(&mut e, &mut pending, &[(1, 1, "120"), (1, 2, "w / 3")]);
        assert_eq!(e["parameters"], json!([{"name": "w", "value": 120.0}, {"name": "h", "value": "w / 3"}]));
    }

    #[test]
    fn a_preset_value_is_set_and_cleared() {
        let (mut e, mut pending) = (plate(), Pending::default());
        assert_eq!(preset_run(&mut e, &mut pending, &[(2, 2, "w / 4"), (3, 1, " ")]), None);
        assert_eq!(e["presets"], json!({"big": {"w": 200.0, "h": "w / 4"}, "small": {"h": 20.0}}));
    }

    #[test]
    fn a_preset_is_renamed_unless_nameless_or_taken() {
        let (mut e, mut pending) = (plate(), Pending::default());
        assert_eq!(preset_run(&mut e, &mut pending, &[(2, 0, " huge ")]), None);
        assert_eq!(e["presets"]["huge"], json!({"w": 200.0}));
        assert_eq!(preset_run(&mut e, &mut pending, &[(3, 0, "huge")]).as_deref(), Some("`huge` is a preset already"));
        assert_eq!(preset_run(&mut e, &mut pending, &[(3, 0, " ")]).as_deref(), Some("A preset needs a name"));
        assert!(e["presets"].get("small").is_some() && e["presets"].get("big").is_none());
    }

    #[test]
    fn a_new_preset_waits_for_its_name() {
        let (mut e, mut pending) = (plate(), Pending::default());
        assert_eq!(preset_run(&mut e, &mut pending, &[(4, 2, "30")]), None);
        assert_eq!(pending, ["", "", "30"].map(String::from));
        assert_eq!(e["presets"].as_object().unwrap().len(), 2);
        assert_eq!(preset_run(&mut e, &mut pending, &[(4, 0, "mid")]), None);
        assert!(pending.is_empty());
        assert_eq!(e["presets"]["mid"], json!({"h": 30.0}));
        assert_eq!(preset_run(&mut e, &mut pending, &[(5, 0, "mid")]).as_deref(), Some("`mid` is a preset already"));
        assert_eq!(pending[0], "mid", "kept to be renamed");
    }

    #[test]
    fn a_pasted_block_adds_presets() {
        let (mut e, mut pending) = (plate(), Pending::default());
        let why = preset_run(&mut e, &mut pending, &[(4, 0, "a"), (4, 1, "1"), (5, 0, "b"), (5, 2, "h"), (6, 0, "a")]);
        assert_eq!(why.as_deref(), Some("`a` is a preset already"));
        assert_eq!((&e["presets"]["a"], &e["presets"]["b"]), (&json!({"w": 1.0}), &json!({"h": "h"})));
    }

    #[test]
    fn presets_are_removed_and_the_key_dropped_when_none_is_left() {
        let mut e = plate();
        remove_presets(&mut e, &[0, 1, 2, 9]);
        assert_eq!(e["presets"], json!({"small": {"w": 50.0, "h": 20.0}}));
        remove_presets(&mut e, &[2]);
        assert!(e.get("presets").is_none());
    }

    #[test]
    fn a_part_is_replaced() {
        let ps = vec![text("Лист "), fraction("a", "б")];
        assert_eq!(with_part(ps.clone(), 1, Slot::Under, "в".into()), vec![text("Лист "), fraction("a", "в")]);
        assert_eq!(with_part(ps, 0, Slot::Text, "Круг".into()), vec![text("Круг"), fraction("a", "б")]);
    }

    #[test]
    fn a_fraction_splits_the_text_at_the_cursor() {
        let (ps, new) = split_text(vec![text("Лист ГОСТ")], 0, 5);
        assert_eq!((ps, new), (vec![text("Лист "), fraction("", ""), text("ГОСТ")], 1));
        let (ps, new) = split_text(vec![fraction("a", "б"), text("Лист")], 1, 0);
        assert_eq!((ps, new), (vec![fraction("a", "б"), fraction("", ""), text("Лист")], 1));
        let (ps, new) = split_text(vec![text("Лист")], 0, 4);
        assert_eq!((ps, new), (vec![text("Лист"), fraction("", "")], 1));
    }

    #[test]
    fn a_fraction_goes_after_a_fraction_or_at_the_end() {
        let ps = vec![fraction("a", "б"), text("Лист")];
        assert_eq!(split_text(ps.clone(), 0, 3), (vec![fraction("a", "б"), fraction("", ""), text("Лист")], 1));
        assert_eq!(insert_fraction(ps, 2), (vec![fraction("a", "б"), text("Лист"), fraction("", "")], 2));
        assert_eq!(insert_fraction(Vec::new(), 0), (vec![fraction("", "")], 0));
    }

    #[test]
    fn the_parameters_are_a_table() {
        let t = parameters(&inspect(), &["n".into(), "1".into()].to_vec(), &I18n::default());
        assert_eq!(t.rows().len(), 5, "header, three parameters, a new one");
        assert_eq!(t.copy((0, 0), (0, 2)), "Name\tValue\tResult");
        assert_eq!(t.copy((1, 0), (3, 2)), "a\t5\t5\nb\ta * 2\t10\nc\tzz\tunknown `zz`");
        assert_eq!(t.copy((4, 0), (4, 2)), "n\t1\t");
        let ok = editable(t.rows().len());
        assert!(ok(2, 1) && ok(4, 0) && ok(5, 0) && ok(6, 1));
        assert!(!ok(2, 0) && !ok(2, 2) && !ok(0, 1) && !ok(4, 2));
    }

    #[test]
    fn a_changed_value_is_set() {
        let mut pending = Default::default();
        let (sent, error) = requests(&[(1, 1, "7,5"), (2, 1, "a * 2"), (3, 1, " "), (1, 0, "x"), (1, 2, "9")], &mut pending);
        same(&sent, &[set("a", json!(7.5))]);
        assert_eq!(error, None, "unchanged, empty and read-only cells send nothing");
    }

    #[test]
    fn a_new_parameter_has_a_name_and_a_value() {
        let mut pending = Default::default();
        same(&requests(&[(4, 0, "w"), (4, 1, "a + 1")], &mut pending).0, &[set("w", json!("a + 1"))]);
        assert!(pending.is_empty());
        same(&requests(&[(4, 0, "w")], &mut pending).0, &[set("w", json!(0.0))]);
        // A value without a name stays in the row; the name comes later.
        let (sent, _) = requests(&[(4, 1, "3")], &mut pending);
        assert!(sent.is_empty() && pending == ["", "3"].map(String::from));
        same(&requests(&[(4, 0, "z")], &mut pending).0, &[set("z", json!(3.0))]);
    }

    #[test]
    fn a_taken_name_is_an_error() {
        let mut pending = Default::default();
        let (sent, error) = requests(&[(4, 0, "a"), (4, 1, "2")], &mut pending);
        assert!(sent.is_empty());
        assert_eq!(error.as_deref(), Some("`a` is a parameter already"));
        assert_eq!(pending, ["a", "2"].map(String::from), "kept to be renamed");
    }

    #[test]
    fn a_pasted_block_adds_parameters() {
        let mut pending = Default::default();
        let (sent, error) = requests(&[(4, 0, "p"), (4, 1, "1"), (5, 0, "q"), (5, 1, "p * 2"), (6, 0, "p"), (6, 1, "8")], &mut pending);
        same(&sent, &[set("p", json!(1.0)), set("q", json!("p * 2"))]);
        assert_eq!(error.as_deref(), Some("`p` is a parameter already"), "the third repeats the first");
    }

    #[test]
    fn clearing_a_value_is_refused() {
        let mut pending = vec!["k".to_string(), "1".to_string()];
        let (sent, _) = requests(&[(1, 1, ""), (4, 0, ""), (4, 1, "")], &mut pending);
        assert!(sent.is_empty() && pending.iter().all(String::is_empty), "the new row cleared");
    }

    #[test]
    fn rows_are_removed_but_a_variants_inherited() {
        let removed = |i: &Json, rows: &[usize]| format!("{:?}", remove_requests(i, rows));
        assert_eq!(
            removed(&inspect(), &[0, 1, 3, 4]),
            format!("{:?}", [Request::Command("remove_parameter", json!({"name": "a"})), Request::Command("remove_parameter", json!({"name": "c"}))])
        );
        let mut variant = inspect();
        variant["level"] = json!("v");
        variant["levels"] = json!([{"name": "v", "own_parameters": ["b"]}]);
        assert_eq!(removed(&variant, &[1, 2, 3]), format!("{:?}", [Request::Command("remove_parameter", json!({"name": "b"}))]));
    }

    fn library() -> Vec<Json> {
        vec![
            json!({"name": "Сталь 3", "designation": "Лист [ГОСТ 19903 | Ст3]", "density": 7850.0, "description": "общая"}),
            json!({"name": "АМг2", "density": 2670.0}),
        ]
    }

    fn material_edits(edits: &[(usize, usize, &str)], pending: &mut Pending) -> (Vec<Request>, Option<String>) {
        let edits: Vec<Edit> = edits.iter().map(|&(r, c, t)| (r, c, t.to_string())).collect();
        record_requests(&MATERIALS, &library(), &json!({}), pending, &edits, &I18n::default())
    }

    fn put(element: Json, was: Option<&str>) -> Request {
        put_library("material", element, was)
    }

    #[test]
    fn the_materials_are_a_table() {
        let pending = ["Н".into(), String::new(), "1,5".into(), String::new()].to_vec();
        let t = records(&MATERIALS, &library(), &pending, &I18n::default());
        assert_eq!(t.rows().len(), 4, "header, two materials, a new one");
        assert_eq!(t.copy((0, 0), (0, 3)), "Name\tDesignation\tDensity (kg/m³)\tDescription");
        assert_eq!(t.copy((1, 0), (2, 3)), "Сталь 3\tЛист [ГОСТ 19903 | Ст3]\t7850\tобщая\nАМг2\t\t2670\t");
        assert_eq!(t.copy((3, 0), (3, 3)), "Н\t\t1,5\t");
        assert!(editable_records(1, 0) && editable_records(3, 3) && !editable_records(0, 1));
    }

    #[test]
    fn a_changed_cell_puts_the_material() {
        let mut pending = Default::default();
        let (sent, error) = material_edits(&[(2, 2, "2,7"), (2, 1, "Лист"), (2, 3, "")], &mut pending);
        let want = put(json!({"name": "АМг2", "designation": "Лист", "density": 2.7}), Some("АМг2"));
        same(&sent, &[want]);
        assert_eq!(error, None);
        let (sent, _) = material_edits(&[(1, 1, ""), (1, 3, ""), (1, 0, "Сталь 20")], &mut pending);
        same(&sent, &[put(json!({"name": "Сталь 20", "density": 7850.0}), Some("Сталь 3"))]);
    }

    #[test]
    fn an_unchanged_or_refused_cell_sends_nothing() {
        let mut pending = Default::default();
        let (sent, error) = material_edits(&[(1, 0, "Сталь 3"), (1, 2, "7850"), (3, 5, "x")], &mut pending);
        assert!(sent.is_empty() && error.is_none());
        for (edit, why) in [
            ((1, 0, " "), "A material needs a name. To remove a row: select it whole and press Delete"),
            ((1, 2, "много"), "The density is a number above zero, in kg/m³"),
            ((1, 2, "0"), "The density is a number above zero, in kg/m³"),
            ((1, 0, "АМг2"), "`АМг2` is a material already"),
        ] {
            let (sent, error) = material_edits(&[edit], &mut pending);
            assert!(sent.is_empty(), "{edit:?}");
            assert_eq!(error.as_deref(), Some(why));
        }
    }

    #[test]
    fn a_new_material_waits_for_its_name() {
        let mut pending = Default::default();
        let (sent, _) = material_edits(&[(3, 2, "8,0"), (3, 1, "Круг")], &mut pending);
        assert!(sent.is_empty() && pending == ["", "Круг", "8,0", ""].map(String::from));
        let (sent, _) = material_edits(&[(3, 0, " Сталь 45 ")], &mut pending);
        same(&sent, &[put(json!({"name": "Сталь 45", "designation": "Круг", "density": 8.0}), None)]);
        assert!(pending.is_empty());
    }

    #[test]
    fn a_new_material_with_a_bad_field_or_a_taken_name_stays() {
        let mut pending = Default::default();
        let (sent, error) = material_edits(&[(3, 0, "М1"), (3, 2, "-1")], &mut pending);
        assert!(sent.is_empty() && error.is_some() && pending[0] == "М1", "kept to be corrected");
        let (sent, error) = material_edits(&[(3, 0, "АМг2")], &mut pending);
        assert!(sent.is_empty());
        assert_eq!(error.as_deref(), Some("`АМг2` is a material already"));
    }

    #[test]
    fn materials_are_removed_by_name() {
        let got = remove_record_requests(&MATERIALS, &library(), &[0, 2, 7]);
        same(&got, &[Request::Command("remove_library", json!({"level": "material", "name": "АМг2"}))]);
    }

    fn rules() -> Vec<Json> {
        vec![
            json!({"name": "Лист 2", "material": "Сталь 3", "kind": "sheet", "thickness": 2.0, "radius": "1.5 * t", "k_factor": 0.44,
                "corner_gap": "t", "relief_diameter": "2 * t"}),
            json!({"name": "Деталь", "material": "Сталь 3", "kind": "part"}),
        ]
    }

    fn rule_edits(edits: &[(usize, usize, &str)], pending: &mut Pending) -> (Vec<Request>, Option<String>) {
        let edits: Vec<Edit> = edits.iter().map(|&(r, c, t)| (r, c, t.to_string())).collect();
        record_requests(&RULES, &rules(), &json!({"material": "Сталь 3"}), pending, &edits, &I18n::default())
    }

    #[test]
    fn the_rules_are_a_table() {
        let pending = vec!["Н".to_string(), "Part".to_string()];
        let t = records(&RULES, &rules(), &pending, &I18n::default());
        assert_eq!(t.rows().len(), 4, "header, two rules, a new one");
        assert_eq!(
            t.copy((0, 0), (0, 10)),
            "Name\tKind\tThickness (mm)\tBend radius (mm or of t)\tK-factor\tCorner gap (mm or of t)\tRelief Ø (mm or of t)\t\
             Bend relief width (mm or of t)\tBend relief depth (mm or of t)\tCut width (mm or of t)\tDescription"
        );
        assert_eq!(t.copy((1, 0), (2, 10)), "Лист 2\tSheet\t2\t1.5 * t\t0.44\tt\t2 * t\t\t\t\t\nДеталь\tPart\t\t\t\t\t\t\t\t\t");
        assert_eq!(t.copy((3, 0), (3, 10)), "Н\tPart\t\t\t\t\t\t\t\t\t");
    }

    /// The `kerf` of the rule put by the one request in `sent`.
    fn sent_kerf(sent: &[Request]) -> Json {
        match sent {
            [Request::Command("put_library", p)] => p["element"]["kerf"].clone(),
            _ => panic!("{sent:?}"),
        }
    }

    #[test]
    fn a_new_rule_takes_the_material_and_parses_its_kind() {
        let mut pending = Default::default();
        let (sent, error) =
            rule_edits(&[(3, 0, "Лист 3"), (3, 1, "sheet"), (3, 2, "3,5"), (3, 3, "2 * t"), (3, 4, "0,4"), (3, 5, "0"), (3, 6, "8")], &mut pending);
        let want = json!({"material": "Сталь 3", "name": "Лист 3", "kind": "sheet", "thickness": 3.5, "radius": "2 * t", "k_factor": 0.4,
            "corner_gap": 0.0, "relief_diameter": 8.0});
        same(&sent, &[put_library("rule", want, None)]);
        assert_eq!(error, None);
        assert!(pending.is_empty());
        let (sent, error) = rule_edits(&[(3, 0, "Лист 4"), (3, 1, "sheet"), (3, 2, "2"), (3, 3, "t"), (3, 9, "0,2")], &mut pending);
        let want = json!({"material": "Сталь 3", "name": "Лист 4", "kind": "sheet", "thickness": 2.0, "radius": "t", "kerf": 0.2});
        same(&sent, &[put_library("rule", want, None)]);
        assert_eq!(error, None);
        let (sent, _) = rule_edits(&[(3, 0, "Лист 5"), (3, 1, "sheet"), (3, 2, "2"), (3, 3, "t"), (3, 9, "0.1 * t")], &mut pending);
        assert_eq!(sent_kerf(&sent), json!("0.1 * t"));
        let (sent, _) = rule_edits(&[(3, 0, "Д"), (3, 1, "PART")], &mut pending);
        same(&sent, &[put_library("rule", json!({"material": "Сталь 3", "name": "Д", "kind": "part"}), None)]);
    }

    #[test]
    fn a_rule_the_library_would_refuse_is_not_sent() {
        let mut pending = Default::default();
        for (edits, why) in [
            (vec![(3, 0, "Д"), (3, 1, "part"), (3, 2, "2")], "A part's rule has no thickness, bend radius or other sheet fields"),
            (vec![(3, 0, "Д"), (3, 1, "part"), (3, 4, "0.4")], "A part's rule has no thickness, bend radius or other sheet fields"),
            (vec![(3, 0, "Д"), (3, 1, "sheet"), (3, 4, "1,5")], "The K-factor is a number from 0 to 1"),
            (vec![(3, 0, "Д"), (3, 1, "sheet"), (3, 5, "-t")], "The corner gap is a number in mm, not below zero, or a formula of the thickness t"),
            (vec![(3, 0, "Д"), (3, 1, "sheet"), (3, 6, "0")], "The relief's Ø is a number in mm above zero, or a formula of the thickness t"),
            (vec![(3, 0, "Д"), (3, 1, "sheet"), (3, 9, "0")], "The cut's width is a number in mm above zero, or a formula of the thickness t"),
            (vec![(3, 0, "Д"), (3, 1, "sheet"), (3, 9, "-t")], "The cut's width is a number in mm above zero, or a formula of the thickness t"),
            (vec![(3, 0, "Д"), (3, 2, "2")], "The kind is Sheet or Part"),
            (vec![(3, 0, "Д"), (3, 1, "tube")], "The kind is Sheet or Part"),
            (vec![(3, 0, "Д"), (3, 1, "sheet"), (3, 3, "-1")], "The bend radius is a number in mm above zero, or a formula of the thickness t"),
            (vec![(3, 0, "Д"), (3, 1, "sheet"), (3, 3, "2 * q")], "The bend radius is a number in mm above zero, or a formula of the thickness t"),
            (vec![(3, 0, "Д"), (3, 1, "sheet"), (3, 2, "0")], "The thickness is a number above zero, in mm"),
            (vec![(3, 0, "Д"), (3, 1, "sheet")], "The thickness is a number above zero, in mm"),
            (vec![(3, 0, "Д"), (3, 1, "sheet"), (3, 2, "2")], "The bend radius is a number in mm above zero, or a formula of the thickness t"),
            (
                vec![(3, 0, "Д"), (3, 1, "sheet"), (3, 2, "2"), (3, 3, "0")],
                "The bend radius is a number in mm above zero, or a formula of the thickness t",
            ),
            (vec![(3, 0, "Деталь")], "`Деталь` is a rule already"),
            (vec![(1, 0, " ")], "A rule needs a name. To remove a row: select it whole and press Delete"),
            (vec![(2, 2, "1")], "A part's rule has no thickness, bend radius or other sheet fields"),
        ] {
            let (sent, error) = rule_edits(&edits, &mut pending);
            assert!(sent.is_empty(), "{edits:?}");
            assert_eq!(error.as_deref(), Some(why), "{edits:?}");
            pending.clear();
        }
    }

    /// A sheet rule filled in cell by cell is told what is still needed in the window's language,
    /// not in the library's English.
    #[test]
    fn a_rule_half_filled_says_so_in_russian() {
        let ru = I18n::of("ru");
        for row in [["Д", "Лист", "", ""], ["Д", "Лист", "2", ""], ["Д", "Лист", "2", "0"], ["Д", "Лист", "0.4", "t - 0.5"]] {
            let mut e = json!({"name": row[0], "material": "Сталь"});
            for (key, text) in RULES.keys.iter().zip(row).skip(1) {
                set_field(&mut e, key, field_value(&RULES, key, text, &ru).unwrap());
            }
            let why = check_record(&RULES, &e, &ru).unwrap_err();
            assert!(!why.is_ascii() && !why.contains('`'), "{row:?}: {why}");
        }
    }

    #[test]
    fn rules_are_removed_by_name() {
        let got = remove_record_requests(&RULES, &rules(), &[0, 2, 7]);
        same(&got, &[Request::Command("remove_library", json!({"level": "rule", "name": "Деталь"}))]);
    }

    #[test]
    fn small_viewport_scrolls_to_new_rule() {
        let entries = rules().into_iter().cycle().take(30).collect::<Vec<_>>();
        let table = records(&RULES, &entries, &Pending::default(), &I18n::default());
        let last = (table.rows().len() - 1, table.columns().len() - 1);
        let editor = Editor { cursor: (last.0 - 1, last.1 - 1), ..Editor::default() };
        let mut h = egui_kittest::Harness::builder().with_size([300.0, 140.0]).build_ui_state(
            |ui, (editor, table, id): &mut (Editor, Table, Option<egui::Id>)| {
                *id = Some(ui.make_persistent_id(egui::IdSalt::new("scroll_area")));
                editor.show(ui, table, &editable_records, 1.0, &I18n::default(), &Extra::default());
            },
            (editor, table, None),
        );
        h.run();
        for key in [Key::ArrowRight, Key::ArrowDown] {
            h.event(Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE });
            h.run();
        }
        assert_eq!(h.state().0.cursor, last);
        let scroll = egui::scroll_area::State::load(&h.ctx, h.state().2.unwrap()).unwrap();
        assert!(scroll.offset.x > 0.0 && scroll.offset.y > 0.0, "{scroll:?}");
    }

    /// A captured cell shows the prompt in place of its value; the table itself keeps it, and a
    /// cell the filter hides is not prompted (D376).
    #[test]
    fn a_captured_cell_shows_the_prompt() {
        let mut t = Table::new(vec![30.0, 30.0], 2);
        t.set(1, 1, "Ctrl+S");
        let prompt = "Press a key combination…";
        let shown = capture_prompt(&t, &[], Some(((1, 1), prompt))).unwrap();
        assert_eq!(shown.cell(1, 1), prompt);
        assert_eq!(t.cell(1, 1), "Ctrl+S", "the table itself is not changed");
        assert_eq!(capture_prompt(&t, &[0, 1], Some(((1, 1), prompt))).unwrap().cell(1, 1), prompt);
        assert!(capture_prompt(&t, &[0], Some(((1, 1), prompt))).is_none(), "the cell is filtered out");
        assert!(capture_prompt(&t, &[], None).is_none(), "nothing is captured");
    }

    /// A double click on a cell the source marks for capture asks for a key instead of typing; on
    /// another cell it starts the text edit as before (D376).
    #[test]
    fn a_double_click_captures_what_the_source_marks() {
        let mut t = Table::new(vec![40.0, 40.0], 3);
        for (r, text) in [(0, "Name"), (1, "One"), (2, "Two")] {
            t.set(r, 0, text);
            t.set(r, 1, "Ctrl+S");
        }
        let lay = layout(&t);
        type State = (Editor, Table, Vec<(usize, usize)>, Vec<Edit>);
        let state: State = (Editor::default(), t, Vec::new(), Vec::new());
        let mut h = egui_kittest::Harness::builder().with_size([500.0, 300.0]).with_step_dt(1.0 / 60.0).build_ui_state(
            |ui, (editor, table, starts, edits): &mut State| {
                let cell = |r: usize, c: usize| c == 1 && r >= 1;
                let capture = Capture { cell: &cell, at: None };
                let editable = |r: usize, _: usize| r >= 1;
                let out = editor.show(ui, table, &editable, 1.0, &I18n::default(), &Extra { hover: None, capture: Some(&capture), choices: None });
                starts.extend(out.start_capture);
                edits.extend(out.edits);
            },
            state,
        );
        h.run();
        let button = h.get_by_label("Fraction").rect();
        let origin = egui::pos2(button.min.x, button.max.y + h.ctx.style_of(h.ctx.theme()).spacing.item_spacing.y);
        let centre = |at: (usize, usize)| on_screen(origin, SCALE, lay.cell(at.0, at.1).unwrap()).center();
        let double_click = |h: &mut egui_kittest::Harness<'_, State>, at| {
            h.hover_at(at);
            for pressed in [true, false, true, false] {
                h.event(Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
                h.step();
            }
            h.run();
        };
        double_click(&mut h, centre((1, 1)));
        assert_eq!(h.state().2, [(1, 1)], "the capture cell asks for a key");
        assert!(h.state().0.editing.is_none(), "no text edit starts there");
        // Past the double click's interval: the next two clicks are a double click of their own.
        for _ in 0..40 {
            h.step();
        }
        double_click(&mut h, centre((1, 0)));
        assert_eq!(h.state().2, [(1, 1)], "only the capture cell asks for a key");
        assert!(h.state().0.editing.is_some(), "the other cell is typed into");
        h.event(Event::Text("x".into()));
        h.step();
        h.event(Event::Key { key: Key::Enter, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE });
        h.run();
        assert_eq!(h.state().3, [(1, 0, "Onex".to_string())], "typed into the cell it had");
    }

    /// The editor as the window shows it: a material's fraction drawn, its under line edited by
    /// a double-click on it, and the Fraction button pressed while a text part is edited.
    #[test]
    fn a_fraction_is_edited_where_it_is_clicked() {
        let mut t = records(&MATERIALS, &library(), &Pending::default(), &I18n::default());
        t.set(1, 1, "Лист [Б-ПН | Ст3]");
        let width = crate::fonts::measure().expect("the bundled GOST fonts");
        // The header row the editor makes taller for a header wider than its column (D377).
        let lay = layout(&t);
        let wide = (0..t.columns().len())
            .any(|c| lay.cell(0, c).is_some_and(|cell| datum_table::two_lines(t.cell(0, c), cell, datum_table::TEXT, &width).is_some()));
        if wide {
            t.set_height(0, datum_table::TWO_LINE_ROW);
        }
        let lay = layout(&t);
        let state = (Editor::default(), t.clone(), Vec::<Edit>::new());
        let mut h = egui_kittest::Harness::builder().with_size([800.0, 200.0]).with_step_dt(1.0 / 60.0).build_ui_state(
            |ui, (editor, table, edits): &mut (Editor, Table, Vec<Edit>)| {
                edits.extend(editor.show(ui, table, &editable_records, 1.0, &I18n::default(), &Extra::default()).edits);
            },
            state,
        );
        h.run();
        // The cell's line laid out as the editor lays it out, under the button's row.
        let button = h.get_by_label("Fraction").rect();
        let origin = egui::pos2(button.min.x, button.max.y + h.ctx.style_of(h.ctx.theme()).spacing.item_spacing.y);
        let line = place(&pieces(t.cell(1, 1)), lay.cell(1, 1).unwrap(), datum_table::TEXT, &width);
        let centre = |slot: Slot| on_screen(origin, SCALE, line.boxes.iter().find(|b| b.slot == slot).unwrap().rect).center();
        let (under, word) = (centre(Slot::Under), centre(Slot::Text));
        let press = |h: &mut egui_kittest::Harness<'_, (Editor, Table, Vec<Edit>)>, at: egui::Pos2| {
            h.hover_at(at);
            for pressed in [true, false] {
                h.event(Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
                h.step();
            }
        };
        let enter = |h: &mut egui_kittest::Harness<'_, (Editor, Table, Vec<Edit>)>, text: &str| {
            h.event(Event::Text(text.into()));
            h.step();
            h.event(Event::Key { key: Key::Enter, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE });
            h.run();
        };
        press(&mut h, under);
        press(&mut h, under);
        h.run();
        enter(&mut h, "08пс");
        let edits = std::mem::take(&mut h.state_mut().2);
        assert_eq!(edits.len(), 1, "{edits:?}");
        let (r, c, text) = &edits[0];
        assert_eq!((*r, *c), (1, 1));
        assert!(text.starts_with("Лист [Б-ПН | ") && text.contains("08пс") && text.ends_with(']'), "the under line edited: {text}");
        press(&mut h, word);
        press(&mut h, word);
        h.run();
        press(&mut h, button.center());
        h.run();
        enter(&mut h, "x");
        let edits = std::mem::take(&mut h.state_mut().2);
        assert!(edits.iter().any(|(_, _, t)| t.contains("[x | ]")), "a new fraction, its over line typed: {edits:?}");
    }

    /// A small table drawn with the bundled GOST faces (D378, stage 3): a header split into two
    /// lines, a material fraction, a value cut off by a narrow column and an empty cell. The
    /// snapshot is the picture to look at: the text sits in its boxes, centred and cut as before.
    #[test]
    fn the_editor_draws_gost_text() {
        let mut t = Table::new(vec![36.0, 18.0, 22.0], 4);
        t.set(0, 0, "Наименование материала");
        t.set(0, 1, "Код");
        t.set(0, 2, "Масса");
        t.set(1, 0, "Лист [Б-ПН | Ст3]");
        t.set(1, 1, "Ст3");
        t.set(1, 2, "1,25");
        t.set(2, 1, "Очень длинное значение");
        let state = (Editor::default(), t, Vec::<Edit>::new());
        let mut h = egui_kittest::Harness::builder().with_size([800.0, 300.0]).build_ui_state(
            |ui, (editor, table, edits): &mut (Editor, Table, Vec<Edit>)| {
                edits.extend(editor.show(ui, table, &|r, _| r >= 1, 1.0, &I18n::default(), &Extra::default()).edits);
            },
            state,
        );
        crate::fonts::register(&h.ctx);
        h.run();
        // Rendering a snapshot needs a GPU adapter, which CI runners have none of; the picture
        // is the acceptance artefact, taken and looked at locally (UPDATE_SNAPSHOTS=1 rewrites it).
        if std::env::var_os("CI").is_none() {
            h.snapshot("the_editor_draws_gost_text");
        }
    }

    /// Delete on a whole row removes it, as the menu's Delete rows; on part of a row it clears the
    /// cells (a material removed by clearing its name was refused: a material needs a name).
    #[test]
    fn delete_on_a_whole_row_removes_it() {
        let t = records(&MATERIALS, &library(), &Pending::default(), &I18n::default());
        let run = |from: (usize, usize), to: (usize, usize)| {
            let editor = Editor { anchor: from, cursor: to, ..Editor::default() };
            let mut h = egui_kittest::Harness::builder().with_size([800.0, 200.0]).build_ui_state(
                |ui, (editor, table, out): &mut (Editor, Table, Output)| {
                    let o = editor.show(ui, table, &editable_records, 1.0, &I18n::default(), &Extra::default());
                    out.edits.extend(o.edits);
                    out.delete.extend(o.delete);
                },
                (editor, t.clone(), Output::default()),
            );
            h.run();
            h.event(Event::Key { key: Key::Delete, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE });
            h.run();
            let out = std::mem::take(&mut h.state_mut().2);
            (out.edits, out.delete)
        };
        let last = MATERIALS.keys.len() - 1;
        let (edits, delete) = run((2, 0), (2, last));
        assert!(edits.is_empty() && delete == [2], "{edits:?} {delete:?}");
        let (edits, delete) = run((2, 0), (2, last - 1));
        assert!(delete.is_empty() && edits.len() == last, "{edits:?} {delete:?}");
    }

    /// The filter keeps the header and the rows a search finds; without a query, every row.
    #[test]
    fn the_filter_keeps_the_header_and_the_rows_it_finds() {
        let t = records(&MATERIALS, &library(), &Pending::default(), &I18n::default());
        assert_eq!(row_map(&t, ""), (0..t.rows().len()).collect::<Vec<_>>(), "no query, every row");
        assert_eq!(row_map(&t, "амг"), [0, 2], "a name, in any case");
        assert_eq!(row_map(&t, "ГОСТ"), [0, 1], "a designation");
        assert_eq!(row_map(&t, "2670"), [0, 2], "a number");
        assert_eq!(row_map(&t, "zz"), [0], "the header alone");
        let kept = rows_of(&t, &row_map(&t, "амг"));
        assert_eq!((kept.rows().len(), kept.cell(0, 0), kept.cell(1, 0)), (2, "Name", "АМг2"));
    }

    /// The editor numbers its rows as the whole table does: what it reports of the rows shown, and
    /// of those past them (a paste), is what the source's own rows are.
    #[test]
    fn the_output_rows_are_the_whole_table_s() {
        let mut out = Output {
            edits: [(0, 1, "a"), (1, 0, "b"), (2, 1, "c"), (3, 1, "d")].iter().map(|&(r, c, t)| (r, c, t.to_string())).collect(),
            delete: vec![1, 3],
            start_capture: Some((3, 1)),
        };
        to_original(&mut out, &[0, 2, 5], 7);
        assert_eq!(out.edits.iter().map(|e| e.0).collect::<Vec<_>>(), [0, 2, 5, 7], "past the rows shown, past the table's");
        assert_eq!(out.delete, [2, 7]);
        assert_eq!(out.start_capture, Some((7, 1)), "the captured cell too");
        let mut all = Output { edits: vec![(3, 1, "d".into())], delete: vec![2], ..Default::default() };
        to_original(&mut all, &[], 7);
        assert_eq!((all.edits[0].0, all.delete[0]), (3, 2), "no filter, the rows as they are");
    }

    /// The search field keeps the keyboard: a letter typed in it filters the rows and starts no
    /// cell, the arrows, Enter and Tab move nothing in the grid, and Escape clears what was typed.
    #[test]
    fn the_search_field_keeps_the_keys_until_escape() {
        let t = records(&MATERIALS, &library(), &Pending::default(), &I18n::default());
        let mut h = egui_kittest::Harness::builder().with_size([800.0, 200.0]).build_ui_state(
            |ui, (editor, table, out): &mut (Editor, Table, Output)| {
                let o = editor.show(ui, table, &editable_records, 1.0, &I18n::default(), &Extra::default());
                out.edits.extend(o.edits);
                out.delete.extend(o.delete);
            },
            (Editor::default(), t, Output::default()),
        );
        h.run();
        let button = h.get_by_label("Fraction").rect();
        let search = egui::pos2(button.max.x + h.ctx.style_of(h.ctx.theme()).spacing.item_spacing.x + 20.0, button.center().y);
        let click = |h: &mut egui_kittest::Harness<'_, (Editor, Table, Output)>| {
            h.hover_at(search);
            for pressed in [true, false] {
                h.event(Event::PointerButton { pos: search, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
                h.step();
            }
            h.run();
            assert!(h.state().0.search_focused, "the field took the keyboard");
        };
        let key = |key| Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE };
        let cursor = h.state().0.cursor;
        click(&mut h);
        h.event(Event::Text("амг".into()));
        h.run();
        assert_eq!(h.state().0.filter, "амг", "the letter went to the field");
        assert!(h.state().0.editing.is_none() && h.state().2.edits.is_empty(), "no cell started");
        h.event(key(Key::ArrowDown));
        h.run();
        assert_eq!(h.state().0.cursor, cursor, "the grid's cursor stayed");
        h.event(key(Key::Escape));
        h.run();
        assert!(h.state().0.filter.is_empty(), "Escape cleared the filter");
        // The keys that end the field's focus: the grid takes them not at all.
        for end in [Key::Enter, Key::Tab] {
            click(&mut h);
            h.event(key(end));
            h.run();
            assert_eq!(h.state().0.cursor, cursor, "{end:?} moved the grid");
            assert!(h.state().0.editing.is_none() && h.state().2.edits.is_empty(), "{end:?} started a cell");
        }
    }
}
