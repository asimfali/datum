//! Drawing sheets, standard templates, borders and title blocks (D378, D379).
//!
//! No standard constants (ESKD, ISO, ASME) are hardcoded in this module: sheet sizes, multiples,
//! margins, stroke weights, title blocks (e.g. forms 1, 2, 2a) and side stamps are loaded from
//! JSON standard templates (`library/drawing/*.json`).
//!
//! Sheet coordinates are in millimetres with origin `(0, 0)` at the bottom-left corner of the
//! sheet, `+X` right and `+Y` up (matching CAD and PDF coordinates).

use std::collections::BTreeMap;
use std::fmt;

use datum_table::{Piece, Span, Table, layout_merged, pieces, place};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::font::{FontError, FontStore, Slant, TextStyle};

/// A rectangle in sheet coordinates (mm, origin at bottom-left, `+Y` up).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SheetRect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

/// Sheet orientation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Orientation {
    Portrait,
    Landscape,
}

/// Horizontal alignment of text inside a cell.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Align {
    #[default]
    Left,
    Center,
    Right,
}

/// Semantic stroke weight of a drawing line (widths in mm come from the standard template).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StrokeKind {
    Thick,
    Thin,
}

/// Where a side stamp table is anchored relative to the sheet frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StampAnchor {
    FrameBottomRightInside,
    FrameBottomLeftOutside,
    FrameTopLeftInside,
}

/// Errors produced when loading a standard template or laying out a sheet.
#[derive(Clone, Debug, PartialEq)]
pub enum SheetError {
    Json(String),
    InvalidTemplate(String),
    UnknownFormat(String),
    UnknownTitleBlock(String),
    Font(FontError),
}

impl fmt::Display for SheetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Json(msg) => write!(f, "invalid drawing standard JSON: {msg}"),
            Self::InvalidTemplate(msg) => write!(f, "invalid drawing standard template: {msg}"),
            Self::UnknownFormat(name) => write!(f, "unknown sheet format `{name}`"),
            Self::UnknownTitleBlock(name) => write!(f, "unknown title block `{name}`"),
            Self::Font(err) => err.fmt(f),
        }
    }
}

impl std::error::Error for SheetError {}

impl From<FontError> for SheetError {
    fn from(value: FontError) -> Self {
        Self::Font(value)
    }
}

/// Margins from the sheet outer edge to the inner drawing frame, in millimetres.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Margins {
    pub left: f64,
    pub top: f64,
    pub right: f64,
    pub bottom: f64,
}

/// Line thicknesses in millimetres defined by the standard.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Strokes {
    pub thick: f64,
    pub thin: f64,
}

impl Strokes {
    pub fn width_mm(&self, kind: StrokeKind) -> f64 {
        match kind {
            StrokeKind::Thick => self.thick,
            StrokeKind::Thin => self.thin,
        }
    }
}

/// Default text parameters for a standard template.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DefaultText {
    pub font: String,
    #[serde(default)]
    pub slant: Slant,
    pub height_mm: f64,
    #[serde(default = "default_one")]
    pub width_factor: f64,
    #[serde(default = "default_min_width_factor")]
    pub min_width_factor: f64,
}

fn default_one() -> f64 {
    1.0
}

fn default_min_width_factor() -> f64 {
    0.65
}

fn default_span() -> usize {
    1
}

/// A base sheet format (e.g. A4 = 210 × 297 mm).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FormatSpec {
    pub short_mm: f64,
    pub long_mm: f64,
    pub default_orientation: Orientation,
}

/// Rule for derived multiple formats of a base format (e.g. `A4x3`..`A4x9`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MultipleRule {
    pub min: u32,
    pub max: u32,
    pub default_orientation: Orientation,
}

/// Configuration of multiple formats in a standard template.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MultiplesSpec {
    pub separator: String,
    #[serde(default)]
    pub rules: BTreeMap<String, MultipleRule>,
}

/// A horizontal grid segment inside a table that uses the thin stroke width.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ThinHorizontal {
    pub row: usize,
    pub col_start: usize,
    pub col_end: usize,
}

/// One cell of a title block or side stamp template.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CellTemplate {
    pub row: usize,
    pub col: usize,
    #[serde(default = "default_span")]
    pub row_span: usize,
    #[serde(default = "default_span")]
    pub col_span: usize,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height_mm: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slant: Option<Slant>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width_factor: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_width_factor: Option<f64>,
    #[serde(default)]
    pub align: Align,
}

/// A grid-based table template for a title block or side stamp.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TableTemplate {
    pub columns_mm: Vec<f64>,
    pub rows_mm: Vec<f64>,
    #[serde(default)]
    pub thin_h: Vec<ThinHorizontal>,
    #[serde(default)]
    pub cells: Vec<CellTemplate>,
}

impl TableTemplate {
    pub fn total_width_mm(&self) -> f64 {
        self.columns_mm.iter().copied().sum()
    }

    pub fn total_height_mm(&self) -> f64 {
        self.rows_mm.iter().copied().sum()
    }
}

/// An additional stamp placed relative to the sheet frame (e.g. left filing margin or rotated
/// top-left designation).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SideStampTemplate {
    pub name: String,
    pub anchor: StampAnchor,
    #[serde(default)]
    pub rotation_deg: f64,
    pub table: TableTemplate,
}

/// Complete JSON standard template for sheets, borders, title blocks and side stamps.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StandardTemplate {
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub default_format: String,
    pub default_title_block: String,
    pub chain_gap_mm: f64,
    pub margins_mm: Margins,
    pub strokes_mm: Strokes,
    pub text: DefaultText,
    pub formats: BTreeMap<String, FormatSpec>,
    #[serde(default)]
    pub multiples: Option<MultiplesSpec>,
    pub title_blocks: BTreeMap<String, TableTemplate>,
    #[serde(default)]
    pub side_stamps: Vec<SideStampTemplate>,
}

impl StandardTemplate {
    /// Parses and validates a standard template from JSON.
    pub fn from_json(json: &str) -> Result<Self, SheetError> {
        let tpl: Self = serde_json::from_str(json).map_err(|e| SheetError::Json(e.to_string()))?;
        tpl.validate()?;
        Ok(tpl)
    }

    /// Validates template geometry, dimensions and cell bounds.
    pub fn validate(&self) -> Result<(), SheetError> {
        if self.name.trim().is_empty() {
            return Err(SheetError::InvalidTemplate("template `name` must not be empty".into()));
        }
        if !self.strokes_mm.thick.is_finite() || self.strokes_mm.thick <= 0.0 || !self.strokes_mm.thin.is_finite() || self.strokes_mm.thin <= 0.0 {
            return Err(SheetError::InvalidTemplate("stroke widths must be positive finite numbers".into()));
        }
        if !self.chain_gap_mm.is_finite() || self.chain_gap_mm < 0.0 {
            return Err(SheetError::InvalidTemplate("`chain_gap_mm` must be non-negative".into()));
        }
        for (name, fmt) in &self.formats {
            if !fmt.short_mm.is_finite() || fmt.short_mm <= 0.0 || !fmt.long_mm.is_finite() || fmt.long_mm <= 0.0 {
                return Err(SheetError::InvalidTemplate(format!("format `{name}` has non-positive dimensions")));
            }
        }
        if !self.formats.contains_key(&self.default_format) {
            return Err(SheetError::InvalidTemplate(format!("`default_format` `{}` not in `formats`", self.default_format)));
        }
        if !self.title_blocks.contains_key(&self.default_title_block) {
            return Err(SheetError::InvalidTemplate(format!("`default_title_block` `{}` not in `title_blocks`", self.default_title_block)));
        }
        for (name, table) in &self.title_blocks {
            validate_table(name, table)?;
        }
        for stamp in &self.side_stamps {
            validate_table(&stamp.name, &stamp.table)?;
            if !matches!(stamp.rotation_deg as i32, 0 | 90 | 180 | 270) || (stamp.rotation_deg.fract() != 0.0) {
                return Err(SheetError::InvalidTemplate(format!("side stamp `{}` rotation must be 0, 90, 180 or 270 degrees", stamp.name)));
            }
        }
        Ok(())
    }

    /// Resolves a format name (`"A4"`, `"A3"`, `"A4x3"`, …) and optional orientation to outer sheet
    /// dimensions `[width_mm, height_mm]`.
    pub fn resolve_format(&self, format: &str, orientation: Option<Orientation>) -> Result<[f64; 2], SheetError> {
        if let Some(spec) = self.formats.get(format) {
            let orient = orientation.unwrap_or(spec.default_orientation);
            return Ok(orient_dims(spec.short_mm, spec.long_mm, orient));
        }
        if let Some(mult) = &self.multiples
            && !mult.separator.is_empty()
            && let Some((base_name, factor_str)) = format.split_once(&mult.separator)
            && let (Some(base), Some(rule), Ok(factor)) = (self.formats.get(base_name), mult.rules.get(base_name), factor_str.parse::<u32>())
            && factor >= rule.min
            && factor <= rule.max
        {
            let a = base.long_mm;
            let b = base.short_mm * f64::from(factor);
            let (short, long) = if a <= b { (a, b) } else { (b, a) };
            let orient = orientation.unwrap_or(rule.default_orientation);
            return Ok(orient_dims(short, long, orient));
        }
        Err(SheetError::UnknownFormat(format.to_string()))
    }
}

fn orient_dims(short: f64, long: f64, orientation: Orientation) -> [f64; 2] {
    match orientation {
        Orientation::Portrait => [short, long],
        Orientation::Landscape => [long, short],
    }
}

fn validate_table(name: &str, table: &TableTemplate) -> Result<(), SheetError> {
    if table.columns_mm.is_empty() || table.rows_mm.is_empty() {
        return Err(SheetError::InvalidTemplate(format!("table `{name}` must have at least one column and row")));
    }
    if table.columns_mm.iter().any(|&w| !w.is_finite() || w <= 0.0) || table.rows_mm.iter().any(|&h| !h.is_finite() || h <= 0.0) {
        return Err(SheetError::InvalidTemplate(format!("table `{name}` has non-positive column or row size")));
    }
    let rows = table.rows_mm.len();
    let cols = table.columns_mm.len();
    for cell in &table.cells {
        if cell.row_span == 0 || cell.col_span == 0 || cell.row.saturating_add(cell.row_span) > rows || cell.col.saturating_add(cell.col_span) > cols
        {
            return Err(SheetError::InvalidTemplate(format!(
                "table `{name}` cell ({}, {}) span {}×{} exceeds {}×{} grid",
                cell.row, cell.col, cell.row_span, cell.col_span, rows, cols
            )));
        }
    }
    Ok(())
}

/// Parameters of a single drawing sheet (mirrors `Op::Sheet` in `datum-ops`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SheetSpec {
    pub format: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orientation: Option<Orientation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title_block: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gap_mm: Option<f64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub properties: BTreeMap<String, String>,
}

/// A line segment in sheet coordinates (mm, `+Y` up).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SheetLine {
    pub from: [f64; 2],
    pub to: [f64; 2],
    pub stroke: StrokeKind,
    pub width_mm: f64,
}

/// A text fragment placed on a sheet (mm, `+Y` up) with its resolved style and effective
/// compression (`style.width_factor`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PlacedText {
    pub text: String,
    /// Bottom-left anchor of the text baseline in sheet coordinates (mm), rotated by
    /// `style.angle_deg`.
    pub anchor: [f64; 2],
    /// Measured width of the text after `style.width_factor`, in millimetres.
    pub width_mm: f64,
    pub style: TextStyle,
    pub align: Align,
    /// True when the string was compressed below its nominal `width_factor` to fit the cell.
    pub compressed: bool,
}

/// Deterministic geometric layout of a drawing sheet ready for PDF export or screen rendering.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SheetLayout {
    pub format: String,
    pub size_mm: [f64; 2],
    /// Left X coordinate of the sheet on the horizontal drawing canvas (D379).
    pub origin_x_mm: f64,
    /// Inner drawing frame in sheet-local coordinates (mm, `+Y` up).
    pub frame: SheetRect,
    /// All border, title block, side stamp and fraction lines in sheet-local coordinates.
    pub lines: Vec<SheetLine>,
    /// All placed text items in sheet-local coordinates.
    pub texts: Vec<PlacedText>,
    /// Canonical `blake3` hash of the laid-out sheet.
    pub hash: [u8; 32],
}

/// Merges property maps in cascade order: later layers override earlier ones (e.g. project →
/// document/model → sheet).
pub fn merge_properties(layers: &[&BTreeMap<String, String>]) -> BTreeMap<String, String> {
    let mut merged = BTreeMap::new();
    for layer in layers {
        for (k, v) in *layer {
            merged.insert(k.clone(), v.clone());
        }
    }
    merged
}

/// Substitutes `{key}` placeholders in `template` using `props`. Missing keys expand to an empty
/// string.
pub fn substitute_placeholders(template: &str, props: &BTreeMap<String, String>) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        if let Some(close) = after.find('}') {
            let key = &after[..close];
            if !key.is_empty() && !key.contains('{') {
                if let Some(val) = props.get(key) {
                    out.push_str(val);
                }
                rest = &after[close + 1..];
                continue;
            }
        }
        out.push('{');
        rest = after;
    }
    out.push_str(rest);
    out
}

/// Lays out a single sheet from `template`, `spec`, resolved `props` and `fonts` at horizontal
/// canvas position `origin_x_mm`.
pub fn layout_sheet(
    template: &StandardTemplate,
    spec: &SheetSpec,
    props: &BTreeMap<String, String>,
    fonts: &FontStore,
    origin_x_mm: f64,
) -> Result<SheetLayout, SheetError> {
    let size_mm = template.resolve_format(&spec.format, spec.orientation)?;
    let m = template.margins_mm;
    let frame = SheetRect { x: m.left, y: m.bottom, w: size_mm[0] - m.left - m.right, h: size_mm[1] - m.bottom - m.top };
    if frame.w <= 0.0 || frame.h <= 0.0 {
        return Err(SheetError::InvalidTemplate(format!("margins exceed sheet `{}` dimensions", spec.format)));
    }

    let effective_props = merge_properties(&[props, &spec.properties]);
    let mut lines = Vec::new();
    let mut texts = Vec::new();

    // Inner drawing frame (4 thick segments).
    let thick = template.strokes_mm.width_mm(StrokeKind::Thick);
    let x0 = frame.x;
    let y0 = frame.y;
    let x1 = frame.x + frame.w;
    let y1 = frame.y + frame.h;
    lines.push(SheetLine { from: [x0, y0], to: [x1, y0], stroke: StrokeKind::Thick, width_mm: thick });
    lines.push(SheetLine { from: [x1, y0], to: [x1, y1], stroke: StrokeKind::Thick, width_mm: thick });
    lines.push(SheetLine { from: [x1, y1], to: [x0, y1], stroke: StrokeKind::Thick, width_mm: thick });
    lines.push(SheetLine { from: [x0, y1], to: [x0, y0], stroke: StrokeKind::Thick, width_mm: thick });

    // Title block (default from template unless explicitly set to empty string).
    let tb_name = spec.title_block.as_deref().unwrap_or(&template.default_title_block);
    if !tb_name.is_empty() {
        let tb = template.title_blocks.get(tb_name).ok_or_else(|| SheetError::UnknownTitleBlock(tb_name.to_string()))?;
        place_table_block(template, tb, StampAnchor::FrameBottomRightInside, 0.0, frame, &effective_props, fonts, &mut lines, &mut texts)?;
    }

    // Side stamps (e.g. left filing margin, rotated top-left designation).
    for stamp in &template.side_stamps {
        place_table_block(template, &stamp.table, stamp.anchor, stamp.rotation_deg, frame, &effective_props, fonts, &mut lines, &mut texts)?;
    }

    let hash = compute_sheet_hash(&spec.format, size_mm, origin_x_mm, frame, &lines, &texts);
    Ok(SheetLayout { format: spec.format.clone(), size_mm, origin_x_mm, frame, lines, texts, hash })
}

/// Lays out a horizontal chain of sheets along `+X` (D379). Changing a sheet's format in the
/// middle shifts every following sheet deterministically by the new width plus `gap_mm`.
pub fn layout_sheet_chain(
    template: &StandardTemplate,
    sheets: &[(&SheetSpec, &BTreeMap<String, String>)],
    fonts: &FontStore,
) -> Result<Vec<SheetLayout>, SheetError> {
    let mut out = Vec::with_capacity(sheets.len());
    let mut cursor_x = 0.0;
    for (idx, (spec, props)) in sheets.iter().enumerate() {
        let laid = layout_sheet(template, spec, props, fonts, cursor_x)?;
        let gap = spec.gap_mm.unwrap_or(template.chain_gap_mm);
        cursor_x += laid.size_mm[0];
        if idx + 1 < sheets.len() {
            cursor_x += gap;
        }
        out.push(laid);
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn place_table_block(
    template: &StandardTemplate,
    table_tpl: &TableTemplate,
    anchor: StampAnchor,
    rotation_deg: f64,
    frame: SheetRect,
    props: &BTreeMap<String, String>,
    fonts: &FontStore,
    lines_out: &mut Vec<SheetLine>,
    texts_out: &mut Vec<PlacedText>,
) -> Result<(), SheetError> {
    let mut table = Table::new(table_tpl.columns_mm.clone(), table_tpl.rows_mm.len());
    for (r, &h) in table_tpl.rows_mm.iter().enumerate() {
        table.set_height(r, h);
    }
    let spans: Vec<Span> = table_tpl.cells.iter().map(|c| Span { row: c.row, col: c.col, row_span: c.row_span, col_span: c.col_span }).collect();
    let grid = layout_merged(&table, &spans);
    let [tw, th] = grid.size();
    let xform = BlockTransform::new(anchor, rotation_deg, frame, tw, th);

    // Emit grid lines, classifying thin horizontal segments from `table_tpl.thin_h`.
    for seg in &grid.lines {
        let stroke = classify_grid_line(*seg, &grid.xs, &grid.ys, &table_tpl.thin_h);
        let width_mm = template.strokes_mm.width_mm(stroke);
        lines_out.push(SheetLine { from: xform.point(seg[0]), to: xform.point(seg[1]), stroke, width_mm });
    }

    // Emit cell text and fraction bars.
    let thin_mm = template.strokes_mm.width_mm(StrokeKind::Thin);
    for cell in &table_tpl.cells {
        let resolved = substitute_placeholders(&cell.text, props);
        let trimmed = resolved.trim();
        if trimmed.is_empty() {
            continue;
        }
        let span = Span { row: cell.row, col: cell.col, row_span: cell.row_span, col_span: cell.col_span };
        let Some(rect) = grid.span(span) else { continue };

        let nominal_wf = cell.width_factor.unwrap_or(template.text.width_factor);
        let min_wf = cell.min_width_factor.unwrap_or(template.text.min_width_factor);
        let height_mm = cell.height_mm.unwrap_or(template.text.height_mm);
        let slant = cell.slant.unwrap_or(template.text.slant);
        let base_style = TextStyle {
            font: template.text.font.clone(),
            slant,
            height_mm,
            width_factor: nominal_wf,
            min_width_factor: Some(min_wf),
            angle_deg: rotation_deg,
        };
        let face = fonts.resolve(&base_style.font, base_style.slant)?;

        let cell_pieces = pieces(trimmed);
        let pad = datum_table::PAD.min(rect.w * 0.15);
        let available_w = (rect.w - 2.0 * pad).max(0.1);

        let (effective_wf, compressed) = fit_pieces_width(face, &cell_pieces, &base_style, available_w)?;
        let style = TextStyle { width_factor: effective_wf, ..base_style };
        let small_style = TextStyle { height_mm: style.height_mm * datum_table::STACK, ..style.clone() };

        let measure = |text: &str, h: f64| -> f64 { face.measure_width_mm(text, h, style.width_factor) };
        let mut laid = place(&cell_pieces, rect, style.height_mm, &measure);

        // Compute content span to apply Left / Center / Right alignment inside `rect`.
        let content_min_x = laid.boxes.iter().map(|b| b.rect.x).fold(f64::INFINITY, f64::min);
        let content_max_x = laid.boxes.iter().map(|b| b.rect.x + b.rect.w).fold(f64::NEG_INFINITY, f64::max);
        let content_w = if content_max_x > content_min_x { content_max_x - content_min_x } else { 0.0 };
        let target_x = match cell.align {
            Align::Left => rect.x + pad,
            Align::Center => rect.x + (rect.w - content_w) * 0.5,
            Align::Right => rect.x + rect.w - pad - content_w,
        };
        let dx = if content_min_x.is_finite() { target_x - content_min_x } else { 0.0 };

        for bar in &mut laid.bars {
            let p0 = [bar[0][0] + dx, bar[0][1]];
            let p1 = [bar[1][0] + dx, bar[1][1]];
            lines_out.push(SheetLine { from: xform.point(p0), to: xform.point(p1), stroke: StrokeKind::Thin, width_mm: thin_mm });
        }

        for boxed in &laid.boxes {
            let text_str = match (&cell_pieces[boxed.piece], boxed.slot) {
                (Piece::Text(t), _) => t.as_str(),
                (Piece::Fraction { over, .. }, datum_table::Slot::Over) => over.as_str(),
                (Piece::Fraction { under, .. }, datum_table::Slot::Under) => under.as_str(),
                _ => "",
            };
            if text_str.is_empty() {
                continue;
            }
            let item_style = match boxed.slot {
                datum_table::Slot::Text => style.clone(),
                datum_table::Slot::Over | datum_table::Slot::Under => small_style.clone(),
            };
            let item_w = face.measure_width_mm(text_str, item_style.height_mm, item_style.width_factor);
            // Centre fractions horizontally over/under their bar; place baseline at box bottom.
            let bx = boxed.rect.x + dx + (boxed.rect.w - item_w) * 0.5;
            let by_bottom = boxed.rect.y + boxed.rect.h;
            texts_out.push(PlacedText {
                text: text_str.to_string(),
                anchor: xform.point([bx, by_bottom]),
                width_mm: item_w,
                style: item_style,
                align: cell.align,
                compressed,
            });
        }
    }

    Ok(())
}

/// Computes the effective `width_factor` for `cell_pieces` so they fit inside `available_w`,
/// compressing down to `base_style.min_width_factor` if needed.
fn fit_pieces_width(
    face: &crate::font::FontFace,
    cell_pieces: &[Piece],
    base_style: &TextStyle,
    available_w: f64,
) -> Result<(f64, bool), SheetError> {
    if let [Piece::Text(single)] = cell_pieces {
        let fit = face.fit_width(single, base_style, available_w)?;
        let compressed = fit.width_factor < base_style.width_factor - 1e-9;
        return Ok((fit.width_factor, compressed));
    }
    let small_h = base_style.height_mm * datum_table::STACK;
    let mut nominal_w = 0.0;
    for piece in cell_pieces {
        match piece {
            Piece::Text(t) => nominal_w += face.measure_width_mm(t, base_style.height_mm, base_style.width_factor),
            Piece::Fraction { over, under } => {
                let ow = face.measure_width_mm(over, small_h, base_style.width_factor);
                let uw = face.measure_width_mm(under, small_h, base_style.width_factor);
                nominal_w += ow.max(uw).max(base_style.height_mm);
            }
        }
    }
    if nominal_w <= available_w || nominal_w <= 0.0 {
        return Ok((base_style.width_factor, false));
    }
    let min_wf = base_style.min_width_factor.unwrap_or(base_style.width_factor);
    let needed = base_style.width_factor * (available_w / nominal_w);
    let wf = needed.clamp(min_wf, base_style.width_factor);
    Ok((wf, wf < base_style.width_factor - 1e-9))
}

fn classify_grid_line(seg: [[f64; 2]; 2], xs: &[f64], ys: &[f64], thin_h: &[ThinHorizontal]) -> StrokeKind {
    // Only horizontal segments can match `thin_h`.
    if (seg[0][1] - seg[1][1]).abs() > 1e-9 {
        return StrokeKind::Thick;
    }
    let y = seg[0][1];
    let x0 = seg[0][0].min(seg[1][0]);
    let x1 = seg[0][0].max(seg[1][0]);
    for rule in thin_h {
        let Some(&ry) = ys.get(rule.row) else { continue };
        let (Some(&rx0), Some(&rx1)) = (xs.get(rule.col_start), xs.get(rule.col_end)) else { continue };
        if (y - ry).abs() <= 1e-9 && x0 >= rx0 - 1e-9 && x1 <= rx1 + 1e-9 {
            return StrokeKind::Thin;
        }
    }
    StrokeKind::Thick
}

/// Exact mapping from table-local coordinates `(tx, ty_down)` to sheet coordinates `(sx, sy_up)`
/// for standard 0°, 90°, 180°, 270° block placements.
struct BlockTransform {
    origin: [f64; 2],
    width: f64,
    height: f64,
    rotation_deg: i32,
}

impl BlockTransform {
    fn new(anchor: StampAnchor, rotation_deg: f64, frame: SheetRect, tw: f64, th: f64) -> Self {
        let rot = (rotation_deg as i32).rem_euclid(360);
        let (bw, bh) = match rot {
            90 | 270 => (th, tw),
            _ => (tw, th),
        };
        let origin = match anchor {
            StampAnchor::FrameBottomRightInside => [frame.x + frame.w - bw, frame.y],
            StampAnchor::FrameBottomLeftOutside => [frame.x - bw, frame.y],
            StampAnchor::FrameTopLeftInside => [frame.x, frame.y + frame.h - bh],
        };
        Self { origin, width: tw, height: th, rotation_deg: rot }
    }

    fn point(&self, local: [f64; 2]) -> [f64; 2] {
        let [tx, ty] = local;
        match self.rotation_deg {
            90 => [self.origin[0] + ty, self.origin[1] + tx],
            180 => [self.origin[0] + self.width - tx, self.origin[1] + ty],
            270 => [self.origin[0] + self.height - ty, self.origin[1] + self.width - tx],
            _ => [self.origin[0] + tx, self.origin[1] + self.height - ty],
        }
    }
}

fn compute_sheet_hash(format: &str, size_mm: [f64; 2], origin_x_mm: f64, frame: SheetRect, lines: &[SheetLine], texts: &[PlacedText]) -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    h.update(b"datum-drawing-sheet-v1");
    h.update(&(format.len() as u64).to_le_bytes());
    h.update(format.as_bytes());
    hash_f64(&mut h, size_mm[0]);
    hash_f64(&mut h, size_mm[1]);
    hash_f64(&mut h, origin_x_mm);
    hash_f64(&mut h, frame.x);
    hash_f64(&mut h, frame.y);
    hash_f64(&mut h, frame.w);
    hash_f64(&mut h, frame.h);
    h.update(&(lines.len() as u64).to_le_bytes());
    for line in lines {
        hash_f64(&mut h, line.from[0]);
        hash_f64(&mut h, line.from[1]);
        hash_f64(&mut h, line.to[0]);
        hash_f64(&mut h, line.to[1]);
        h.update(&[match line.stroke {
            StrokeKind::Thick => 1,
            StrokeKind::Thin => 0,
        }]);
        hash_f64(&mut h, line.width_mm);
    }
    h.update(&(texts.len() as u64).to_le_bytes());
    for t in texts {
        h.update(&(t.text.len() as u64).to_le_bytes());
        h.update(t.text.as_bytes());
        hash_f64(&mut h, t.anchor[0]);
        hash_f64(&mut h, t.anchor[1]);
        hash_f64(&mut h, t.width_mm);
        hash_f64(&mut h, t.style.height_mm);
        hash_f64(&mut h, t.style.width_factor);
        hash_f64(&mut h, t.style.angle_deg);
    }
    *h.finalize().as_bytes()
}

fn hash_f64(h: &mut blake3::Hasher, value: f64) {
    // Normalize -0.0 to +0.0 for deterministic hashing.
    let v = if value == 0.0 { 0.0 } else { value };
    h.update(&v.to_bits().to_le_bytes());
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn repo_root() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap().to_path_buf()
    }

    fn eskd_template() -> StandardTemplate {
        let json = std::fs::read_to_string(repo_root().join("library/drawing/eskd.json")).unwrap();
        StandardTemplate::from_json(&json).unwrap()
    }

    fn bundled_fonts() -> FontStore {
        FontStore::load_dirs(&[repo_root().join("fonts")]).unwrap()
    }

    #[test]
    fn resolves_base_and_multiple_formats() {
        let tpl = eskd_template();
        assert_eq!(tpl.resolve_format("A4", None).unwrap(), [210.0, 297.0]);
        assert_eq!(tpl.resolve_format("A4", Some(Orientation::Landscape)).unwrap(), [297.0, 210.0]);
        assert_eq!(tpl.resolve_format("A3", None).unwrap(), [420.0, 297.0]);
        assert_eq!(tpl.resolve_format("A0", None).unwrap(), [1189.0, 841.0]);
        assert_eq!(tpl.resolve_format("A4x3", None).unwrap(), [630.0, 297.0]);
        assert_eq!(tpl.resolve_format("A3x4", None).unwrap(), [1188.0, 420.0]);
        assert!(matches!(tpl.resolve_format("A4x2", None), Err(SheetError::UnknownFormat(_))));
        assert!(matches!(tpl.resolve_format("Letter", None), Err(SheetError::UnknownFormat(_))));
    }

    #[test]
    fn lays_out_form1_form2_form2a_and_side_stamps() {
        let tpl = eskd_template();
        let fonts = bundled_fonts();

        assert_eq!(tpl.title_blocks["form1"].total_width_mm(), 185.0);
        assert_eq!(tpl.title_blocks["form1"].total_height_mm(), 55.0);
        assert_eq!(tpl.title_blocks["form2"].total_width_mm(), 185.0);
        assert_eq!(tpl.title_blocks["form2"].total_height_mm(), 40.0);
        assert_eq!(tpl.title_blocks["form2a"].total_width_mm(), 185.0);
        assert_eq!(tpl.title_blocks["form2a"].total_height_mm(), 15.0);

        let project_props = BTreeMap::from([
            ("org".into(), "ООО «Датум»".into()),
            ("roles.developer".into(), "Симанов".into()),
            ("roles.checker".into(), "Иванов".into()),
            ("roles.n_control".into(), "Петров".into()),
            ("roles.approver".into(), "Смирнов".into()),
            ("litera".into(), "О".into()),
        ]);
        let doc_props = BTreeMap::from([
            ("designation".into(), "АБВГ.123456.001".into()),
            ("title".into(), "Кронштейн крепления".into()),
            ("material".into(), "Лист [Б-ПН-2,0 ГОСТ 19903-2015 | 08пс ГОСТ 16523-97]".into()),
            ("mass".into(), "1,45".into()),
            ("scale".into(), "1:2".into()),
            ("sheet".into(), "1".into()),
            ("sheets".into(), "2".into()),
        ]);
        let merged = merge_properties(&[&project_props, &doc_props]);

        for form in ["form1", "form2", "form2a"] {
            let spec =
                SheetSpec { format: "A3".into(), orientation: None, title_block: Some(form.into()), gap_mm: None, properties: BTreeMap::new() };
            let laid = layout_sheet(&tpl, &spec, &merged, &fonts, 0.0).unwrap();
            assert_eq!(laid.size_mm, [420.0, 297.0]);
            assert_eq!(laid.frame, SheetRect { x: 20.0, y: 5.0, w: 395.0, h: 287.0 });

            // Rotated top-left designation (180 deg) and left filing margin (90 deg) are present.
            assert!(laid.texts.iter().any(|t| t.text == "АБВГ.123456.001" && (t.style.angle_deg - 180.0).abs() < 1e-9));
            assert!(laid.texts.iter().any(|t| t.text == "Инв. № подл." && (t.style.angle_deg - 90.0).abs() < 1e-9));
            // Both thick and thin lines exist.
            assert!(laid.lines.iter().any(|l| l.stroke == StrokeKind::Thick));
            assert!(laid.lines.iter().any(|l| l.stroke == StrokeKind::Thin));
        }

        // Form 1 expands the material fraction into text + over + under pieces.
        let spec1 =
            SheetSpec { format: "A3".into(), orientation: None, title_block: Some("form1".into()), gap_mm: None, properties: BTreeMap::new() };
        let laid1 = layout_sheet(&tpl, &spec1, &merged, &fonts, 0.0).unwrap();
        assert!(laid1.texts.iter().any(|t| t.text == "Лист "));
        assert!(laid1.texts.iter().any(|t| t.text == "Б-ПН-2,0 ГОСТ 19903-2015"));
        assert!(laid1.texts.iter().any(|t| t.text == "08пс ГОСТ 16523-97"));
        assert!(laid1.texts.iter().any(|t| t.text == "ООО «Датум»"));
        assert!(laid1.texts.iter().any(|t| t.text == "Симанов"));
    }

    #[test]
    fn compresses_long_title_block_strings_automatically() {
        let tpl = eskd_template();
        let fonts = bundled_fonts();
        let props = BTreeMap::from([
            ("designation".into(), "ОЧЕНЬ.ДЛИННОЕ.ОБОЗНАЧЕНИЕ.ИЗДЕЛИЯ.123456.789-01СБ".into()),
            ("title".into(), "Корпус распределительного шкафа управления".into()),
        ]);
        let spec = SheetSpec { format: "A4".into(), orientation: None, title_block: Some("form1".into()), gap_mm: None, properties: BTreeMap::new() };
        let laid = layout_sheet(&tpl, &spec, &props, &fonts, 0.0).unwrap();

        let desig = laid.texts.iter().find(|t| t.text == props["designation"] && t.style.angle_deg == 0.0).unwrap();
        assert!(desig.compressed);
        assert!(desig.style.width_factor < 1.0);
        assert!(desig.style.width_factor >= tpl.text.min_width_factor - 1e-9);
    }

    #[test]
    fn sheet_chain_shifts_subsequent_sheets_when_format_changes() {
        let tpl = eskd_template();
        let fonts = bundled_fonts();
        let props1 = BTreeMap::from([("sheet".into(), "1".into()), ("sheets".into(), "2".into())]);
        let props2 = BTreeMap::from([("sheet".into(), "2".into()), ("sheets".into(), "2".into())]);

        let s1_a4 =
            SheetSpec { format: "A4".into(), orientation: None, title_block: Some("form1".into()), gap_mm: None, properties: BTreeMap::new() };
        let s2 = SheetSpec { format: "A3".into(), orientation: None, title_block: Some("form2a".into()), gap_mm: None, properties: BTreeMap::new() };

        let chain_a = layout_sheet_chain(&tpl, &[(&s1_a4, &props1), (&s2, &props2)], &fonts).unwrap();
        assert_eq!(chain_a[0].origin_x_mm, 0.0);
        assert_eq!(chain_a[1].origin_x_mm, 210.0 + tpl.chain_gap_mm);

        let s1_a3 = SheetSpec { format: "A3".into(), ..s1_a4 };
        let chain_b = layout_sheet_chain(&tpl, &[(&s1_a3, &props1), (&s2, &props2)], &fonts).unwrap();
        assert_eq!(chain_b[1].origin_x_mm, 420.0 + tpl.chain_gap_mm);

        // Deterministic hash across repeated calls.
        let chain_b2 = layout_sheet_chain(&tpl, &[(&s1_a3, &props1), (&s2, &props2)], &fonts).unwrap();
        assert_eq!(chain_b[0].hash, chain_b2[0].hash);
        assert_eq!(chain_b[1].hash, chain_b2[1].hash);
    }
}
