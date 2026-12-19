//! Drawing sheets, standard templates, borders and title blocks (D378, D379).
//!
//! No standard constants (ESKD, ISO, ASME) are hardcoded in this module: sheet sizes, multiples,
//! margins, stroke weights, title blocks (e.g. forms 1, 2, 2a) and side stamps are loaded from
//! JSON standard templates (`library/drawing/*.json`).
//!
//! Sheet coordinates are in millimetres with origin `(0, 0)` at the bottom-left corner of the
//! sheet, `+X` right and `+Y` up (matching CAD and PDF coordinates).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use mcadr_table::{Piece, Span, Table, layout_merged, pieces, place};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::font::{FontError, FontFace, FontStore, Slant, TextStyle};
use crate::rich_text::{RichText, layout_rich_text};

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

impl Margins {
    pub fn is_valid(&self) -> bool {
        [self.left, self.top, self.right, self.bottom].into_iter().all(|v| v.is_finite() && v >= 0.0)
    }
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
    #[serde(default)]
    pub bold: bool,
    pub height_mm: f64,
    #[serde(default = "default_one")]
    pub width_factor: f64,
    #[serde(default = "default_min_width_factor")]
    pub min_width_factor: f64,
}

impl DefaultText {
    pub fn is_valid(&self) -> bool {
        !self.font.trim().is_empty()
            && self.height_mm.is_finite()
            && self.height_mm > 0.0
            && self.width_factor.is_finite()
            && self.width_factor > 0.0
            && self.min_width_factor.is_finite()
            && self.min_width_factor > 0.0
            && self.min_width_factor <= self.width_factor
    }
}

fn default_one() -> f64 {
    1.0
}

fn default_view_gap_mm() -> f64 {
    10.0
}

fn default_min_width_factor() -> f64 {
    0.65
}

fn default_span() -> usize {
    1
}

fn is_zero(value: &usize) -> bool {
    *value == 0
}

fn is_zero_f64(value: &f64) -> bool {
    *value == 0.0
}

/// Style-driven cell border weight resolved through the drawing standard (no local mm overrides).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BorderStyle {
    None,
    Thin,
    Thick,
}

impl BorderStyle {
    fn to_stroke_kind(self) -> Option<StrokeKind> {
        match self {
            Self::None => None,
            Self::Thin => Some(StrokeKind::Thin),
            Self::Thick => Some(StrokeKind::Thick),
        }
    }
}

/// Per-edge border overrides for a table cell.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct CellBorders {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top: Option<BorderStyle>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bottom: Option<BorderStyle>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left: Option<BorderStyle>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub right: Option<BorderStyle>,
}

impl CellBorders {
    pub fn is_empty(&self) -> bool {
        self.top.is_none() && self.bottom.is_none() && self.left.is_none() && self.right.is_none()
    }
}

/// Fixed view centres on paper (D456). Aligned projections share one coordinate.
/// The first two entries are the main view's X and Y. The remaining entries
/// are the side view's X and/or the top view's Y, in that order.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewCenters {
    pub single: [f64; 2],
    pub horizontal: [f64; 3],
    pub vertical: [f64; 3],
    pub triple: [f64; 4],
}

impl ViewCenters {
    fn valid(self, [w, h]: [f64; 2]) -> bool {
        let inside = |[x, y]: [f64; 2]| x > 0. && x < w && y > 0. && y < h;
        let [hx, hy, right] = self.horizontal;
        let [vx, vy, below] = self.vertical;
        let [x, y, side, top] = self.triple;
        inside(self.single)
            && inside([hx, hy])
            && hx < right
            && right < w
            && inside([vx, vy])
            && below > 0.
            && below < vy
            && inside([x, y])
            && inside([side, top])
            && x < side
            && top < y
    }
}

/// A base sheet format (e.g. A4 = 210 × 297 mm).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FormatSpec {
    pub short_mm: f64,
    pub long_mm: f64,
    pub default_orientation: Orientation,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub portrait_centers: Option<ViewCenters>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub landscape_centers: Option<ViewCenters>,
}

impl FormatSpec {
    pub fn centers(&self, orientation: Option<Orientation>) -> Option<ViewCenters> {
        match orientation.unwrap_or(self.default_orientation) {
            Orientation::Portrait => self.portrait_centers,
            Orientation::Landscape => self.landscape_centers,
        }
    }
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

/// A thin vertical run along a column boundary, between two row boundaries.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ThinVertical {
    pub col: usize,
    pub row_start: usize,
    pub row_end: usize,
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
    #[serde(default)]
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rich: Option<RichText>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub borders: Option<CellBorders>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height_mm: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slant: Option<Slant>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bold: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width_factor: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_width_factor: Option<f64>,
    #[serde(default)]
    pub align: Align,
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub angle_deg: f64,
}

impl CellTemplate {
    /// A single unmerged cell with the standard's default text style.
    pub fn empty(row: usize, col: usize) -> Self {
        Self {
            row,
            col,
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
        }
    }
}

/// A grid-based table template for a title block or side stamp.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TableTemplate {
    pub columns_mm: Vec<f64>,
    pub rows_mm: Vec<f64>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub header_rows: usize,
    #[serde(default)]
    pub thin_h: Vec<ThinHorizontal>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub thin_v: Vec<ThinVertical>,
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

/// Shape of a linear dimension arrowhead.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DimensionArrow {
    #[default]
    FilledTriangle,
    OutlineTriangle,
}

/// Replacement for arrowheads in tight dimension chains (GOST 2.307-2011 cl. 5.22, figs. 27-28).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ChainTightEnd {
    #[default]
    Dot,
    Tick,
}

/// Ending shape for callout leader lines.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LeaderEnding {
    #[default]
    Arrow,
    Dot,
}

/// Appearance of linear dimensions in sheet millimetres.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct DimensionStyle {
    pub bold: bool,
    pub arrow_length_mm: f64,
    pub arrow_width_mm: f64,
    pub arrow: DimensionArrow,
    pub first_offset_mm: f64,
    pub spacing_mm: f64,
    pub extension_mm: Option<f64>,
    pub extension_gap_mm: f64,
    pub text_gap_mm: Option<f64>,
    pub text_side_gap_mm: Option<f64>,
    pub arrow_gap_mm: Option<f64>,
    pub outside_arrow_tail_mm: Option<f64>,
    pub outside_text_offset_mm: Option<f64>,
    pub outside_line_overrun_mm: Option<f64>,
    pub broken_past_center_mm: Option<f64>,
    pub chain_tight_end: ChainTightEnd,
    pub dot_diameter_mm: Option<f64>,
    pub stagger_gap_mm: Option<f64>,
    pub shelf_angle_deg: f64,
    pub leader_angle_deg: f64,
    pub decimals: u8,
    pub rounding_mm: Option<f64>,
}

impl DimensionStyle {
    pub fn first_offset(self) -> f64 {
        self.first_offset_mm
    }

    pub fn extension(self, height: f64) -> f64 {
        self.extension_mm.unwrap_or_else(|| crate::dimension::extension_overrun_mm(height))
    }

    pub fn text_gap(self, height: f64) -> f64 {
        self.text_gap_mm.unwrap_or_else(|| crate::dimension::text_gap_mm(height))
    }

    pub fn text_side_gap(self, height: f64) -> f64 {
        self.text_side_gap_mm.unwrap_or_else(|| self.text_gap(height))
    }

    pub fn outside_arrow_tail(self) -> f64 {
        self.outside_arrow_tail_mm.unwrap_or(self.arrow_length_mm)
    }

    pub fn outside_text_offset(self, height: f64) -> f64 {
        self.outside_text_offset_mm.unwrap_or_else(|| self.text_side_gap(height))
    }

    pub fn outside_line_overrun(self, height: f64) -> f64 {
        self.outside_line_overrun_mm.unwrap_or_else(|| self.text_side_gap(height).max(1.5))
    }

    pub fn broken_past_center(self) -> f64 {
        self.broken_past_center_mm.unwrap_or(2.0 * self.arrow_length_mm)
    }

    pub fn dot_diameter(self) -> f64 {
        self.dot_diameter_mm.unwrap_or(self.arrow_width_mm)
    }

    pub fn tick_length(self) -> f64 {
        self.dot_diameter_mm.unwrap_or(self.arrow_length_mm)
    }

    pub fn stagger_gap(self, height: f64) -> f64 {
        self.stagger_gap_mm.unwrap_or(3.0 * height)
    }

    pub fn arrow_gap(self) -> f64 {
        self.arrow_gap_mm.unwrap_or(self.arrow_width_mm)
    }

    /// Apex angle of the arrowhead triangle in degrees.
    pub fn arrow_angle_deg(self) -> f64 {
        2.0 * libm::atan2(self.arrow_width_mm * 0.5, self.arrow_length_mm).to_degrees()
    }

    /// Round the displayed length only, never the underlying measurement.
    pub fn format_length(self, value: f64) -> String {
        let value = self.rounding_mm.map_or(value, |step| {
            let rounded = (value / step).round() * step;
            if rounded.is_finite() { rounded } else { value }
        });
        let digits = usize::from(self.decimals.min(6));
        let text = format!("{value:.digits$}");
        let trimmed = if digits == 0 { text.as_str() } else { text.trim_end_matches('0').trim_end_matches('.') };
        if trimmed == "-0" { "0".into() } else { trimmed.replace('.', ",") }
    }

    pub fn valid_rules(self) -> bool {
        let positive = |n: f64| n.is_finite() && n > 0.0;
        let non_negative = |n: f64| n.is_finite() && n >= 0.0;
        [self.first_offset_mm, self.spacing_mm].into_iter().all(positive)
            && non_negative(self.extension_gap_mm)
            && [
                self.extension_mm,
                self.text_side_gap_mm,
                self.arrow_gap_mm,
                self.outside_arrow_tail_mm,
                self.outside_text_offset_mm,
                self.outside_line_overrun_mm,
                self.stagger_gap_mm,
            ]
            .into_iter()
            .flatten()
            .all(non_negative)
            && [self.text_gap_mm, self.broken_past_center_mm, self.dot_diameter_mm, self.rounding_mm].into_iter().flatten().all(positive)
            && self.shelf_angle_deg > 0.0
            && self.shelf_angle_deg < 90.0
            && self.leader_angle_deg > 30.0
            && self.leader_angle_deg < 90.0
            && self.decimals <= 6
    }

    /// Leave the specified clear span between arrow bases.
    pub fn min_inside_span_mm(self) -> f64 {
        2.0 * self.arrow_length_mm + self.arrow_gap()
    }

    pub fn valid_arrow_size(self) -> bool {
        [self.arrow_length_mm, self.arrow_width_mm].into_iter().all(|size| size.is_finite() && size > 0.0)
    }
}

impl Default for DimensionStyle {
    fn default() -> Self {
        Self {
            bold: true,
            arrow_length_mm: 2.5,
            arrow_width_mm: 1.0,
            arrow: DimensionArrow::default(),
            first_offset_mm: 10.0,
            spacing_mm: 7.0,
            extension_mm: None,
            extension_gap_mm: 0.0,
            text_gap_mm: None,
            text_side_gap_mm: None,
            arrow_gap_mm: None,
            outside_arrow_tail_mm: None,
            outside_text_offset_mm: None,
            outside_line_overrun_mm: None,
            broken_past_center_mm: None,
            chain_tight_end: ChainTightEnd::default(),
            dot_diameter_mm: None,
            stagger_gap_mm: None,
            shelf_angle_deg: 60.0,
            leader_angle_deg: 45.0,
            decimals: 2,
            rounding_mm: None,
        }
    }
}

/// Appearance of callout leaders and shelves in sheet millimetres.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct LeaderStyle {
    pub text_gap_mm: Option<f64>,
    pub shelf_overrun_left_mm: Option<f64>,
    pub shelf_overrun_right_mm: Option<f64>,
    pub min_shelf_length_mm: f64,
    pub ending: LeaderEnding,
    pub dot_diameter_mm: Option<f64>,
}

impl LeaderStyle {
    pub fn text_gap(self, height: f64) -> f64 {
        self.text_gap_mm.unwrap_or_else(|| crate::dimension::text_gap_mm(height))
    }

    pub fn shelf_overrun_left(self, height: f64) -> f64 {
        self.shelf_overrun_left_mm.unwrap_or_else(|| self.text_gap(height).max(1.0))
    }

    pub fn shelf_overrun_right(self, height: f64) -> f64 {
        self.shelf_overrun_right_mm.unwrap_or_else(|| self.text_gap(height).max(1.0))
    }

    pub fn dot_diameter(self, fallback_mm: f64) -> f64 {
        self.dot_diameter_mm.unwrap_or(fallback_mm)
    }

    pub fn valid(self) -> bool {
        let positive = |n: f64| n.is_finite() && n > 0.0;
        let non_negative = |n: f64| n.is_finite() && n >= 0.0;
        [self.text_gap_mm, self.dot_diameter_mm].into_iter().flatten().all(positive)
            && [self.shelf_overrun_left_mm, self.shelf_overrun_right_mm].into_iter().flatten().all(non_negative)
            && non_negative(self.min_shelf_length_mm)
    }
}

impl Default for LeaderStyle {
    fn default() -> Self {
        Self {
            text_gap_mm: None,
            shelf_overrun_left_mm: None,
            shelf_overrun_right_mm: None,
            min_shelf_length_mm: 0.0,
            ending: LeaderEnding::default(),
            dot_diameter_mm: None,
        }
    }
}

/// Hatching parameters for section views (GOST 2.306-68).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct HatchStyle {
    /// Hatch line inclination on paper, degrees from +X; not zero.
    pub angle_deg: f64,
    /// Distance between adjacent hatch lines on paper, millimetres.
    pub step_mm: f64,
    /// Regions narrower than this are filled solid instead of hatched; zero disables filling.
    pub narrow_fill_mm: f64,
    /// Clearance kept around sheet texts and dimension numbers.
    pub text_gap_mm: f64,
}

impl Default for HatchStyle {
    fn default() -> Self {
        Self { angle_deg: 45.0, step_mm: 2.5, narrow_fill_mm: 2.0, text_gap_mm: 1.0 }
    }
}

impl HatchStyle {
    pub fn valid(&self) -> bool {
        self.angle_deg.is_finite()
            && (-89.0..=89.0).contains(&self.angle_deg)
            && self.angle_deg != 0.0
            && self.step_mm.is_finite()
            && (1.0..=10.0).contains(&self.step_mm)
            && self.narrow_fill_mm.is_finite()
            && (0.0..=5.0).contains(&self.narrow_fill_mm)
            && self.text_gap_mm.is_finite()
            && (0.0..=5.0).contains(&self.text_gap_mm)
    }
}

fn default_section_alphabet() -> String {
    "АБВГДЕЁЖЗИЙКЛМНОПРСТУФХЦЧШЩЪЫЬЭЮЯ".into()
}

fn default_section_excluded_letters() -> String {
    "ЙОХЪЫЬ".into()
}

/// Section designation parameters (GOST 2.305-2008 cl. 5.8, 6.5-6.7).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct SectionMarkStyle {
    /// Length of each end stroke of the open section line on paper, millimetres.
    pub stroke_length_mm: f64,
    /// Thickness of section-line strokes and arrows as a factor of the standard's thick line.
    pub stroke_width_factor: f64,
    /// Gap between the view contour and the end strokes, and between a stroke end and its arrow.
    pub offset_mm: f64,
    /// Arrowhead length along the viewing direction, millimetres.
    pub arrow_length_mm: f64,
    /// Arrowhead base width across the viewing direction, millimetres.
    pub arrow_width_mm: f64,
    /// Stem length behind the arrowhead base along the viewing direction, millimetres.
    pub arrow_stem_mm: f64,
    /// Designation letter and section-label height as a factor of the text height.
    pub letter_height_factor: f64,
    /// Uppercase letters available for section designations, in assignment order.
    #[serde(default = "default_section_alphabet")]
    pub alphabet: String,
    /// Letters excluded from section designations; letters absent from `alphabet` have no effect.
    #[serde(default = "default_section_excluded_letters")]
    pub excluded_letters: String,
}

impl Default for SectionMarkStyle {
    fn default() -> Self {
        Self {
            stroke_length_mm: 10.0,
            stroke_width_factor: 1.5,
            offset_mm: 2.5,
            arrow_length_mm: 5.0,
            arrow_width_mm: 1.5,
            arrow_stem_mm: 5.0,
            letter_height_factor: 2.0,
            alphabet: default_section_alphabet(),
            excluded_letters: default_section_excluded_letters(),
        }
    }
}

impl SectionMarkStyle {
    /// Letters allowed for section designations, in `alphabet` order without `excluded_letters`.
    pub fn allowed_letters(&self) -> Vec<char> {
        self.alphabet.chars().filter(|letter| !self.excluded_letters.contains(*letter)).collect()
    }

    pub fn valid(&self) -> bool {
        let positive = |value: f64| value.is_finite() && value > 0.0;
        let uppercase = |letter: char| letter.is_alphabetic() && !letter.is_lowercase();
        let mut seen = BTreeSet::new();
        if !self.alphabet.chars().all(|letter| uppercase(letter) && seen.insert(letter)) {
            return false;
        }
        let mut excluded = BTreeSet::new();
        if !self.excluded_letters.chars().all(|letter| uppercase(letter) && excluded.insert(letter)) {
            return false;
        }
        self.stroke_length_mm.is_finite()
            && (8.0..=20.0).contains(&self.stroke_length_mm)
            && positive(self.stroke_width_factor)
            && self.offset_mm.is_finite()
            && (0.0..=10.0).contains(&self.offset_mm)
            && self.offset_mm < self.stroke_length_mm
            && positive(self.arrow_length_mm)
            && positive(self.arrow_width_mm)
            && positive(self.arrow_stem_mm)
            && positive(self.letter_height_factor)
            && !self.allowed_letters().is_empty()
    }
}

/// Built-in line types (dash patterns in sheet millimetres; empty means continuous solid line).
pub const BUILTIN_LINE_TYPES: &[(&str, &[f64])] =
    &[("solid", &[]), ("dashed", &[3.0, 1.5]), ("dash_dot", &[5.0, 1.0, 1.0, 1.0]), ("dash_double_dot", &[6.0, 1.0, 0.8, 1.0, 0.8, 1.0])];

/// Resolved visual properties of a drawing element's assigned layer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ResolvedLayer {
    pub color: [u8; 3],
    pub dash_mm: &'static [f64],
    pub width_mm: f64,
}

/// Returns the dash pattern in millimetres for a built-in line type name.
pub fn line_type_dash_mm(name: &str) -> Option<&'static [f64]> {
    BUILTIN_LINE_TYPES.iter().find(|(key, _)| *key == name).map(|(_, dash)| *dash)
}

/// Parses a `#RRGGBB` hex color string into `[r, g, b]`.
pub fn parse_hex_color(s: &str) -> Option<[u8; 3]> {
    let hex = s.strip_prefix('#')?;
    if hex.len() != 6 || !hex.is_ascii() {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some([r, g, b])
}

/// Formats `[r, g, b]` as a lowercase `#rrggbb` hex color string.
pub fn format_hex_color(rgb: [u8; 3]) -> String {
    format!("#{:02x}{:02x}{:02x}", rgb[0], rgb[1], rgb[2])
}

/// Visual style of a named drawing layer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LayerStyle {
    pub color: String,
    pub line_type: String,
    pub width_mm: f64,
}

impl LayerStyle {
    pub fn is_valid(&self) -> bool {
        parse_hex_color(&self.color).is_some() && line_type_dash_mm(&self.line_type).is_some() && self.width_mm.is_finite() && self.width_mm > 0.0
    }
}

/// Logical drawing element whose visual style is resolved through a named layer.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DrawingElement {
    Contour,
    Hidden,
    Centerline,
    BendUp,
    BendDown,
    DimensionLine,
    ExtensionLine,
    DimensionArrow,
    DimensionText,
    Frame,
    Thin,
    Text,
}

/// Mapping from logical drawing elements to named layers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct LayerAssignments {
    pub contour: String,
    pub hidden: String,
    pub centerline: String,
    pub bend_up: String,
    pub bend_down: String,
    pub dimension_line: String,
    pub extension_line: String,
    pub dimension_arrow: String,
    pub dimension_text: String,
    pub frame: String,
    pub thin: String,
    pub text: String,
}

impl Default for LayerAssignments {
    fn default() -> Self {
        Self {
            contour: "Основной".into(),
            hidden: "Невидимый".into(),
            centerline: "Осевые".into(),
            bend_up: "Гибы".into(),
            bend_down: "Гибы".into(),
            dimension_line: "Размеры".into(),
            extension_line: "Размеры".into(),
            dimension_arrow: "Размеры".into(),
            dimension_text: "Размеры".into(),
            frame: "Основной".into(),
            thin: "Тонкие".into(),
            text: "Текст".into(),
        }
    }
}

impl LayerAssignments {
    pub const ALL_ELEMENTS: &[DrawingElement] = &[
        DrawingElement::Contour,
        DrawingElement::Hidden,
        DrawingElement::Centerline,
        DrawingElement::BendUp,
        DrawingElement::BendDown,
        DrawingElement::DimensionLine,
        DrawingElement::ExtensionLine,
        DrawingElement::DimensionArrow,
        DrawingElement::DimensionText,
        DrawingElement::Frame,
        DrawingElement::Thin,
        DrawingElement::Text,
    ];

    pub fn get(&self, el: DrawingElement) -> &str {
        match el {
            DrawingElement::Contour => &self.contour,
            DrawingElement::Hidden => &self.hidden,
            DrawingElement::Centerline => &self.centerline,
            DrawingElement::BendUp => &self.bend_up,
            DrawingElement::BendDown => &self.bend_down,
            DrawingElement::DimensionLine => &self.dimension_line,
            DrawingElement::ExtensionLine => &self.extension_line,
            DrawingElement::DimensionArrow => &self.dimension_arrow,
            DrawingElement::DimensionText => &self.dimension_text,
            DrawingElement::Frame => &self.frame,
            DrawingElement::Thin => &self.thin,
            DrawingElement::Text => &self.text,
        }
    }

    pub fn get_mut(&mut self, el: DrawingElement) -> &mut String {
        match el {
            DrawingElement::Contour => &mut self.contour,
            DrawingElement::Hidden => &mut self.hidden,
            DrawingElement::Centerline => &mut self.centerline,
            DrawingElement::BendUp => &mut self.bend_up,
            DrawingElement::BendDown => &mut self.bend_down,
            DrawingElement::DimensionLine => &mut self.dimension_line,
            DrawingElement::ExtensionLine => &mut self.extension_line,
            DrawingElement::DimensionArrow => &mut self.dimension_arrow,
            DrawingElement::DimensionText => &mut self.dimension_text,
            DrawingElement::Frame => &mut self.frame,
            DrawingElement::Thin => &mut self.thin,
            DrawingElement::Text => &mut self.text,
        }
    }

    pub fn field_key(el: DrawingElement) -> &'static str {
        match el {
            DrawingElement::Contour => "contour",
            DrawingElement::Hidden => "hidden",
            DrawingElement::Centerline => "centerline",
            DrawingElement::BendUp => "bend_up",
            DrawingElement::BendDown => "bend_down",
            DrawingElement::DimensionLine => "dimension_line",
            DrawingElement::ExtensionLine => "extension_line",
            DrawingElement::DimensionArrow => "dimension_arrow",
            DrawingElement::DimensionText => "dimension_text",
            DrawingElement::Frame => "frame",
            DrawingElement::Thin => "thin",
            DrawingElement::Text => "text",
        }
    }

    pub fn uses_layer(&self, layer_name: &str) -> bool {
        Self::ALL_ELEMENTS.iter().any(|el| self.get(*el) == layer_name)
    }
}

/// Default named layers matching ESKD line conventions.
pub fn default_layers() -> BTreeMap<String, LayerStyle> {
    let layer = |line_type: &str, width_mm: f64| LayerStyle { color: "#000000".into(), line_type: line_type.into(), width_mm };
    BTreeMap::from([
        ("Основной".into(), layer("solid", 0.7)),
        ("Тонкие".into(), layer("solid", 0.35)),
        ("Невидимый".into(), layer("dashed", 0.35)),
        ("Осевые".into(), layer("dash_dot", 0.35)),
        ("Гибы".into(), layer("dash_double_dot", 0.35)),
        ("Размеры".into(), layer("solid", 0.35)),
        ("Текст".into(), layer("solid", 0.35)),
    ])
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
    #[serde(default = "default_view_gap_mm")]
    pub view_gap_mm: f64,
    pub margins_mm: Margins,
    pub strokes_mm: Strokes,
    pub text: DefaultText,
    #[serde(default)]
    pub dimensions: DimensionStyle,
    #[serde(default)]
    pub leaders: LeaderStyle,
    #[serde(default)]
    pub hatch: HatchStyle,
    #[serde(default)]
    pub section_mark: SectionMarkStyle,
    #[serde(default)]
    pub table_pagination: TablePaginationRule,
    #[serde(default)]
    pub pdf: crate::pdf::PdfSettings,
    #[serde(default = "default_layers")]
    pub layers: BTreeMap<String, LayerStyle>,
    #[serde(default)]
    pub layer_assignments: LayerAssignments,
    pub formats: BTreeMap<String, FormatSpec>,
    #[serde(default)]
    pub multiples: Option<MultiplesSpec>,
    pub title_blocks: BTreeMap<String, TableTemplate>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tables: BTreeMap<String, TableTemplate>,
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

    /// Legacy single-sheet standards need not provide the default continuation form.
    pub fn valid_pagination(&self) -> bool {
        let rule = &self.table_pagination;
        rule.valid()
            && (rule.continuation_title_block == TablePaginationRule::DEFAULT_BLOCK || self.title_blocks.contains_key(&rule.continuation_title_block))
    }

    /// Validates template geometry, dimensions and cell bounds.
    pub fn validate(&self) -> Result<(), SheetError> {
        if self.name.trim().is_empty() {
            return Err(SheetError::InvalidTemplate("template `name` must not be empty".into()));
        }
        if !self.dimensions.valid_arrow_size() {
            return Err(SheetError::InvalidTemplate("dimension arrow sizes must be positive finite numbers".into()));
        }
        if !self.dimensions.valid_rules() {
            return Err(SheetError::InvalidTemplate("invalid dimension spacing, precision, rounding or angle".into()));
        }
        if !self.leaders.valid() {
            return Err(SheetError::InvalidTemplate("invalid leader text gap, shelf overrun, minimum length or dot diameter".into()));
        }
        if !self.hatch.valid() {
            return Err(SheetError::InvalidTemplate(
                "invalid hatch parameters: angle must be in -89..=89 and non-zero, step in 1..=10 mm, narrow fill and text gap in 0..=5 mm".into(),
            ));
        }
        if !self.section_mark.valid() {
            return Err(SheetError::InvalidTemplate(
                "invalid section mark parameters: stroke length must be in 8..=20 mm, offset in 0..=10 mm and less than the stroke length, factors, arrows and stem positive, alphabet and excluded letters unique uppercase letters with at least one letter allowed".into(),
            ));
        }
        if !self.pdf.valid() {
            return Err(SheetError::InvalidTemplate("PDF thin_factor must be strictly between zero and one".into()));
        }
        if !self.valid_pagination() {
            return Err(SheetError::InvalidTemplate("invalid table pagination limits or continuation title block".into()));
        }
        if !self.strokes_mm.thick.is_finite() || self.strokes_mm.thick <= 0.0 || !self.strokes_mm.thin.is_finite() || self.strokes_mm.thin <= 0.0 {
            return Err(SheetError::InvalidTemplate("stroke widths must be positive finite numbers".into()));
        }
        if !self.margins_mm.is_valid() {
            return Err(SheetError::InvalidTemplate("sheet margins must be non-negative finite numbers".into()));
        }
        if !self.text.is_valid() {
            return Err(SheetError::InvalidTemplate("default text style parameters must be valid and positive".into()));
        }
        if !self.chain_gap_mm.is_finite() || self.chain_gap_mm < 0.0 {
            return Err(SheetError::InvalidTemplate("`chain_gap_mm` must be non-negative".into()));
        }
        if !self.view_gap_mm.is_finite() || self.view_gap_mm < 0.0 {
            return Err(SheetError::InvalidTemplate("`view_gap_mm` must be non-negative".into()));
        }
        for (name, fmt) in &self.formats {
            for orientation in [Orientation::Portrait, Orientation::Landscape] {
                if let Some(centers) = fmt.centers(Some(orientation))
                    && !centers.valid(orient_dims(fmt.short_mm, fmt.long_mm, orientation))
                {
                    return Err(SheetError::InvalidTemplate(format!("invalid view centers for {name} {orientation:?}")));
                }
            }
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
        for (name, table) in self.title_blocks.iter().chain(&self.tables) {
            validate_table(name, table)?;
        }
        for stamp in &self.side_stamps {
            validate_table(&stamp.name, &stamp.table)?;
            if !matches!(stamp.rotation_deg as i32, 0 | 90 | 180 | 270) || (stamp.rotation_deg.fract() != 0.0) {
                return Err(SheetError::InvalidTemplate(format!("side stamp `{}` rotation must be 0, 90, 180 or 270 degrees", stamp.name)));
            }
        }
        if self.layers.is_empty() {
            return Err(SheetError::InvalidTemplate("`layers` must not be empty".into()));
        }
        for (name, style) in &self.layers {
            if name.trim().is_empty() || name.trim() != name {
                return Err(SheetError::InvalidTemplate(format!("invalid layer name `{name}`")));
            }
            if !style.is_valid() {
                return Err(SheetError::InvalidTemplate(format!("layer `{name}` has invalid color, line type or width")));
            }
        }
        for &el in LayerAssignments::ALL_ELEMENTS {
            let target = self.layer_assignments.get(el);
            if !self.layers.contains_key(target) {
                return Err(SheetError::InvalidTemplate(format!(
                    "layer assignment `{}` references unknown layer `{target}`",
                    LayerAssignments::field_key(el)
                )));
            }
        }
        Ok(())
    }

    pub fn layer_for(&self, el: DrawingElement) -> Option<&LayerStyle> {
        self.layers.get(self.layer_assignments.get(el))
    }

    pub fn resolved_layer(&self, el: DrawingElement) -> ResolvedLayer {
        if let Some(layer) = self.layer_for(el) {
            return ResolvedLayer {
                color: parse_hex_color(&layer.color).unwrap_or([0, 0, 0]),
                dash_mm: line_type_dash_mm(&layer.line_type).unwrap_or(&[]),
                width_mm: layer.width_mm,
            };
        }
        let width_mm = match el {
            DrawingElement::Contour | DrawingElement::Frame => self.strokes_mm.thick,
            _ => self.strokes_mm.thin,
        };
        ResolvedLayer { color: [0, 0, 0], dash_mm: &[], width_mm }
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

/// Check grid dimensions, cell extents and supported rotations before layout.
pub fn validate_table(name: &str, table: &TableTemplate) -> Result<(), SheetError> {
    if table.columns_mm.is_empty() || table.rows_mm.is_empty() {
        return Err(SheetError::InvalidTemplate(format!("table `{name}` must have at least one column and row")));
    }
    if table.columns_mm.iter().any(|&w| !w.is_finite() || w <= 0.0) || table.rows_mm.iter().any(|&h| !h.is_finite() || h <= 0.0) {
        return Err(SheetError::InvalidTemplate(format!("table `{name}` has non-positive column or row size")));
    }
    let rows = table.rows_mm.len();
    let cols = table.columns_mm.len();
    if table.header_rows > rows {
        return Err(SheetError::InvalidTemplate(format!("table `{name}` header_rows {} exceeds {} rows", table.header_rows, rows)));
    }
    for cell in &table.cells {
        if cell.row_span == 0 || cell.col_span == 0 || cell.row.saturating_add(cell.row_span) > rows || cell.col.saturating_add(cell.col_span) > cols
        {
            return Err(SheetError::InvalidTemplate(format!(
                "table `{name}` cell ({}, {}) span {}×{} exceeds {}×{} grid",
                cell.row, cell.col, cell.row_span, cell.col_span, rows, cols
            )));
        }
        if !matches!(cell.angle_deg as i32, 0 | 90 | 180 | 270) || cell.angle_deg.fract() != 0.0 {
            return Err(SheetError::InvalidTemplate(format!(
                "table `{name}` cell ({}, {}) angle_deg must be 0, 90, 180 or 270 degrees",
                cell.row, cell.col
            )));
        }
    }
    Ok(())
}

/// Parameters of a single drawing sheet (mirrors `Op::Sheet` in `mcadr-ops`).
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
    pub element: DrawingElement,
    pub from: [f64; 2],
    pub to: [f64; 2],
    pub stroke: StrokeKind,
    pub width_mm: f64,
}

impl StrokeKind {
    fn element(self) -> DrawingElement {
        match self {
            Self::Thick => DrawingElement::Frame,
            Self::Thin => DrawingElement::Thin,
        }
    }
}

impl SheetLine {
    /// Endpoints for a butt-capped stroke with square ends at the sheet's joints.
    pub fn stroke_endpoints(&self) -> [[f64; 2]; 2] {
        let dx = self.to[0] - self.from[0];
        let dy = self.to[1] - self.from[1];
        let length = libm::hypot(dx, dy);
        if length == 0.0 {
            return [self.from, self.to];
        }
        let half = self.width_mm * 0.5;
        let offset = [dx / length * half, dy / length * half];
        [[self.from[0] - offset[0], self.from[1] - offset[1]], [self.to[0] + offset[0], self.to[1] + offset[1]]]
    }
}

/// A text fragment placed on a sheet (mm, `+Y` up) with its resolved style and effective
/// compression (`style.width_factor`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PlacedText {
    pub element: DrawingElement,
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
    #[serde(default)]
    pub pdf: crate::pdf::PdfSettings,
    #[serde(default)]
    pub colors: BTreeMap<DrawingElement, [u8; 3]>,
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

impl SheetLayout {
    pub fn color(&self, element: DrawingElement) -> [u8; 3] {
        self.colors.get(&element).copied().unwrap_or_default()
    }

    /// Appends view annotations and refreshes the layout hash.
    pub fn append_texts(&mut self, texts: Vec<PlacedText>) {
        self.texts.extend(texts);
        self.hash = compute_sheet_hash(&self.format, self.size_mm, self.origin_x_mm, self.frame, &self.lines, &self.texts, &self.colors);
    }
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

fn sheet_geometry(template: &StandardTemplate, spec: &SheetSpec) -> Result<([f64; 2], SheetRect), SheetError> {
    let size_mm = template.resolve_format(&spec.format, spec.orientation)?;
    let m = template.margins_mm;
    let frame = SheetRect { x: m.left, y: m.bottom, w: size_mm[0] - m.left - m.right, h: size_mm[1] - m.bottom - m.top };
    if frame.w <= 0.0 || frame.h <= 0.0 {
        return Err(SheetError::InvalidTemplate(format!("margins exceed sheet `{}` dimensions", spec.format)));
    }
    Ok((size_mm, frame))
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
    let (size_mm, frame) = sheet_geometry(template, spec)?;
    let effective_props = merge_properties(&[props, &spec.properties]);
    let mut lines = Vec::new();
    let mut texts = Vec::new();

    // Inner drawing frame (4 thick segments).
    let thick = template.strokes_mm.width_mm(StrokeKind::Thick);
    let x0 = frame.x;
    let y0 = frame.y;
    let x1 = frame.x + frame.w;
    let y1 = frame.y + frame.h;
    lines.push(SheetLine { element: DrawingElement::Frame, from: [x0, y0], to: [x1, y0], stroke: StrokeKind::Thick, width_mm: thick });
    lines.push(SheetLine { element: DrawingElement::Frame, from: [x1, y0], to: [x1, y1], stroke: StrokeKind::Thick, width_mm: thick });
    lines.push(SheetLine { element: DrawingElement::Frame, from: [x1, y1], to: [x0, y1], stroke: StrokeKind::Thick, width_mm: thick });
    lines.push(SheetLine { element: DrawingElement::Frame, from: [x0, y1], to: [x0, y0], stroke: StrokeKind::Thick, width_mm: thick });

    // Title block (default from template unless explicitly set to empty string).
    let tb_name = spec.title_block.as_deref().unwrap_or(&template.default_title_block);
    if !tb_name.is_empty() {
        let tb = template.title_blocks.get(tb_name).ok_or_else(|| SheetError::UnknownTitleBlock(tb_name.to_string()))?;
        let xform = BlockTransform::new(StampAnchor::FrameBottomRightInside, 0.0, frame, tb);
        place_table_block(template, tb, xform, frame, &effective_props, fonts, &mut lines, &mut texts)?;
    }

    // Side stamps (e.g. left filing margin, rotated top-left designation).
    for stamp in &template.side_stamps {
        let xform = BlockTransform::new(stamp.anchor, stamp.rotation_deg, frame, &stamp.table);
        place_table_block(template, &stamp.table, xform, frame, &effective_props, fonts, &mut lines, &mut texts)?;
    }

    let colors = LayerAssignments::ALL_ELEMENTS.iter().map(|&el| (el, template.resolved_layer(el).color)).collect();
    let hash = compute_sheet_hash(&spec.format, size_mm, origin_x_mm, frame, &lines, &texts, &colors);
    Ok(SheetLayout { pdf: template.pdf, colors, format: spec.format.clone(), size_mm, origin_x_mm, frame, lines, texts, hash })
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
    xform: BlockTransform,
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

    let has_custom_borders = table_tpl.cells.iter().any(|c| c.borders.as_ref().is_some_and(|b| !b.is_empty()));
    if has_custom_borders {
        emit_table_lines_with_borders(template, table_tpl, &grid, &xform, frame, lines_out);
    } else {
        // Split continuous grid lines where their stroke weight changes.
        for &[start, end] in &grid.lines {
            let [from, to] = [xform.point(start), xform.point(end)];
            if on_frame_edge(from, to, frame) {
                continue;
            }
            let horizontal = start[1] == end[1];
            let (along, across) = if horizontal { (0, 1) } else { (1, 0) };
            let (edges, fixed_edges) = if horizontal { (&grid.xs, &grid.ys) } else { (&grid.ys, &grid.xs) };
            let fixed = start[across];
            let mut thin: Vec<_> = if horizontal {
                table_tpl.thin_h.iter().filter_map(|rule| thin_interval(edges, fixed_edges, fixed, rule.row, rule.col_start, rule.col_end)).collect()
            } else {
                table_tpl.thin_v.iter().filter_map(|rule| thin_interval(edges, fixed_edges, fixed, rule.col, rule.row_start, rule.row_end)).collect()
            };
            thin.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
            let mut emit = |lo, hi, stroke: StrokeKind| {
                let mut from = start;
                let mut to = end;
                from[along] = lo;
                to[along] = hi;
                lines_out.push(SheetLine {
                    element: stroke.element(),
                    from: xform.point(from),
                    to: xform.point(to),
                    stroke,
                    width_mm: template.strokes_mm.width_mm(stroke),
                });
            };
            let mut cursor = start[along];
            let limit = end[along];
            for (lo, hi) in thin {
                let lo = lo.clamp(cursor, limit);
                let hi = hi.min(limit);
                if lo >= hi {
                    continue;
                }
                if cursor < lo {
                    emit(cursor, lo, StrokeKind::Thick);
                }
                emit(lo, hi, StrokeKind::Thin);
                cursor = hi;
            }
            if cursor < limit {
                emit(cursor, limit, StrokeKind::Thick);
            }
        }
    }

    // Emit cell text and fraction bars.
    let thin_mm = template.strokes_mm.width_mm(StrokeKind::Thin);
    for cell in &table_tpl.cells {
        let span = Span { row: cell.row, col: cell.col, row_span: cell.row_span, col_span: cell.col_span };
        let Some(rect) = grid.span(span) else { continue };

        let cell_rot = (cell.angle_deg as i32).rem_euclid(360);
        let effective_angle = (f64::from(xform.rotation_deg) + cell.angle_deg).rem_euclid(360.0);
        let local_rect = match cell_rot {
            90 | 270 => mcadr_table::Rect { x: 0.0, y: 0.0, w: rect.h, h: rect.w },
            _ => mcadr_table::Rect { x: 0.0, y: 0.0, w: rect.w, h: rect.h },
        };

        let nominal_wf = cell.width_factor.unwrap_or(template.text.width_factor);
        let min_wf = cell.min_width_factor.unwrap_or(template.text.min_width_factor);
        let height_mm = cell.height_mm.unwrap_or(template.text.height_mm);
        let slant = cell.slant.unwrap_or(template.text.slant);
        let base_style = TextStyle {
            font: template.text.font.clone(),
            slant,
            bold: cell.bold.unwrap_or(template.text.bold),
            height_mm,
            width_factor: nominal_wf,
            min_width_factor: Some(min_wf),
            angle_deg: effective_angle,
        };

        if let Some(rich) = &cell.rich {
            let resolved = rich.resolve_fields(props);
            if resolved.is_empty() {
                continue;
            }
            let laid = layout_rich_text(&resolved, local_rect, &base_style, cell.align, thin_mm, fonts)?;
            for line in laid.lines {
                lines_out.push(SheetLine {
                    from: xform.point(map_cell_point(rect, cell_rot, line.from)),
                    to: xform.point(map_cell_point(rect, cell_rot, line.to)),
                    element: line.element,
                    stroke: line.stroke,
                    width_mm: line.width_mm,
                });
            }
            for mut text in laid.texts {
                text.anchor = xform.point(map_cell_point(rect, cell_rot, text.anchor));
                texts_out.push(text);
            }
            continue;
        }

        let resolved = substitute_placeholders(&cell.text, props);
        let trimmed = resolved.trim();
        if trimmed.is_empty() {
            continue;
        }
        let face = fonts.resolve_style(&base_style)?;

        let cell_pieces = pieces(trimmed);
        let pad = mcadr_table::PAD.min(local_rect.w * 0.15);
        let available_w = (local_rect.w - 2.0 * pad).max(0.1);

        let style = fit_cell_text(face, &cell_pieces, base_style, available_w)?;
        let compressed = style.width_factor < nominal_wf - 1e-9;
        let small_style = TextStyle { height_mm: style.height_mm * mcadr_table::STACK, ..style.clone() };

        let measure = |text: &str, h: f64| -> f64 { face.measure_width_mm(text, h, style.width_factor) };
        let mut laid = place(&cell_pieces, local_rect, style.height_mm, &measure);

        // Compute content span to apply Left / Center / Right alignment inside `local_rect`.
        let content_min_x = laid.boxes.iter().map(|b| b.rect.x).fold(f64::INFINITY, f64::min);
        let content_max_x = laid.boxes.iter().map(|b| b.rect.x + b.rect.w).fold(f64::NEG_INFINITY, f64::max);
        let content_w = if content_max_x > content_min_x { content_max_x - content_min_x } else { 0.0 };
        let target_x = match cell.align {
            Align::Left => local_rect.x + pad,
            Align::Center => local_rect.x + (local_rect.w - content_w) * 0.5,
            Align::Right => local_rect.x + local_rect.w - pad - content_w,
        };
        let dx = if content_min_x.is_finite() { target_x - content_min_x } else { 0.0 };

        for bar in &mut laid.bars {
            let p0 = map_cell_point(rect, cell_rot, [bar[0][0] + dx, bar[0][1]]);
            let p1 = map_cell_point(rect, cell_rot, [bar[1][0] + dx, bar[1][1]]);
            lines_out.push(SheetLine {
                element: DrawingElement::Thin,
                from: xform.point(p0),
                to: xform.point(p1),
                stroke: StrokeKind::Thin,
                width_mm: thin_mm,
            });
        }

        for boxed in &laid.boxes {
            let text_str = match (&cell_pieces[boxed.piece], boxed.slot) {
                (Piece::Text(t), _) => t.as_str(),
                (Piece::Fraction { over, .. }, mcadr_table::Slot::Over) => over.as_str(),
                (Piece::Fraction { under, .. }, mcadr_table::Slot::Under) => under.as_str(),
                _ => "",
            };
            if text_str.is_empty() {
                continue;
            }
            let item_style = match boxed.slot {
                mcadr_table::Slot::Text => style.clone(),
                mcadr_table::Slot::Over | mcadr_table::Slot::Under => small_style.clone(),
            };
            let item_w = face.measure_width_mm(text_str, item_style.height_mm, item_style.width_factor);
            // Centre fractions horizontally over/under their bar; place baseline at box bottom.
            let bx = boxed.rect.x + dx + (boxed.rect.w - item_w) * 0.5;
            let by_bottom = boxed.rect.y + boxed.rect.h;
            texts_out.push(PlacedText {
                element: DrawingElement::Text,
                text: text_str.to_string(),
                anchor: xform.point(map_cell_point(rect, cell_rot, [bx, by_bottom])),
                width_mm: item_w,
                style: item_style,
                align: cell.align,
                compressed,
            });
        }
    }

    Ok(())
}

fn map_cell_point(rect: mcadr_table::Rect, cell_rot: i32, local: [f64; 2]) -> [f64; 2] {
    let [vx, vy] = local;
    match cell_rot {
        90 => [rect.x + vy, rect.y + rect.h - vx],
        180 => [rect.x + rect.w - vx, rect.y + rect.h - vy],
        270 => [rect.x + rect.w - vy, rect.y + vx],
        _ => [rect.x + vx, rect.y + vy],
    }
}

/// Compresses the cell text horizontally, then reduces its height if it still overflows.
fn fit_cell_text(face: &crate::font::FontFace, cell_pieces: &[Piece], mut style: TextStyle, available_w: f64) -> Result<TextStyle, SheetError> {
    let width = if let [Piece::Text(single)] = cell_pieces {
        let fit = face.fit_width(single, &style, available_w)?;
        style.width_factor = fit.width_factor;
        fit.width_mm
    } else {
        style.validate()?;
        let small_h = style.height_mm * mcadr_table::STACK;
        let advances: Vec<_> = cell_pieces
            .iter()
            .map(|piece| match piece {
                Piece::Text(text) => (face.measure_width_mm(text, style.height_mm, 1.0), 0.0),
                Piece::Fraction { over, under } => {
                    let width = face.measure_width_mm(over, small_h, 1.0).max(face.measure_width_mm(under, small_h, 1.0));
                    (width, style.height_mm)
                }
            })
            .collect();
        let width_at = |factor: f64| advances.iter().map(|&(advance, minimum)| (advance * factor).max(minimum)).sum::<f64>();
        let min_factor = style.min_width_factor.unwrap_or(style.width_factor);
        if width_at(style.width_factor) > available_w {
            if width_at(min_factor) >= available_w {
                style.width_factor = min_factor;
            } else {
                let (mut fits, mut overflows) = (min_factor, style.width_factor);
                for _ in 0..32 {
                    let factor = (fits + overflows) / 2.0;
                    if width_at(factor) <= available_w {
                        fits = factor;
                    } else {
                        overflows = factor;
                    }
                }
                style.width_factor = fits;
            }
        }
        width_at(style.width_factor)
    };
    if width > available_w {
        style.height_mm *= available_w / width;
    }
    Ok(style)
}

// The frame already supplies the shared edge. Painting it twice darkens its antialiased pixels.
fn on_frame_edge(from: [f64; 2], to: [f64; 2], frame: SheetRect) -> bool {
    let x = frame.x..=frame.x + frame.w;
    let y = frame.y..=frame.y + frame.h;
    (from[0] == to[0] && (from[0] == *x.start() || from[0] == *x.end()) && y.contains(&from[1]) && y.contains(&to[1]))
        || (from[1] == to[1] && (from[1] == *y.start() || from[1] == *y.end()) && x.contains(&from[0]) && x.contains(&to[0]))
}

fn thin_interval(edges: &[f64], fixed_edges: &[f64], fixed: f64, boundary: usize, start: usize, end: usize) -> Option<(f64, f64)> {
    if *fixed_edges.get(boundary)? != fixed {
        return None;
    }
    Some((*edges.get(start)?, *edges.get(end)?))
}

#[allow(clippy::too_many_arguments)]
fn emit_table_lines_with_borders(
    template: &StandardTemplate,
    table_tpl: &TableTemplate,
    grid: &mcadr_table::Layout,
    xform: &BlockTransform,
    frame: SheetRect,
    lines_out: &mut Vec<SheetLine>,
) {
    let rows = table_tpl.rows_mm.len();
    let cols = table_tpl.columns_mm.len();
    let mut owner: Vec<Option<usize>> = vec![None; rows * cols];
    for (idx, cell) in table_tpl.cells.iter().enumerate() {
        let r_end = cell.row.saturating_add(cell.row_span).min(rows);
        let c_end = cell.col.saturating_add(cell.col_span).min(cols);
        for r in cell.row..r_end {
            for c in cell.col..c_end {
                owner[r * cols + c] = Some(idx);
            }
        }
    }

    let resolve_edge = |a: Option<BorderStyle>, b: Option<BorderStyle>, default_style: BorderStyle| match (a, b) {
        (Some(x), Some(y)) => x.max(y),
        (Some(x), None) | (None, Some(x)) => x,
        (None, None) => default_style,
    };

    // Horizontal boundaries `r in 0..=rows` across columns `c in 0..cols`.
    for (r, &y) in grid.ys.iter().enumerate() {
        let mut active: Option<(usize, StrokeKind)> = None;
        for c in 0..cols {
            let p0 = xform.point([grid.xs[c], y]);
            let p1 = xform.point([grid.xs[c + 1], y]);
            let stroke = if on_frame_edge(p0, p1, frame)
                || (r > 0 && r < rows && owner[(r - 1) * cols + c].is_some() && owner[(r - 1) * cols + c] == owner[r * cols + c])
            {
                None
            } else {
                let default_style = if table_tpl.thin_h.iter().any(|rule| rule.row == r && c >= rule.col_start && c < rule.col_end) {
                    BorderStyle::Thin
                } else {
                    BorderStyle::Thick
                };
                let above = if r > 0 {
                    owner[(r - 1) * cols + c].and_then(|idx| {
                        let cell = &table_tpl.cells[idx];
                        (cell.row + cell.row_span == r).then(|| cell.borders.as_ref().and_then(|b| b.bottom)).flatten()
                    })
                } else {
                    None
                };
                let below = if r < rows {
                    owner[r * cols + c].and_then(|idx| {
                        let cell = &table_tpl.cells[idx];
                        (cell.row == r).then(|| cell.borders.as_ref().and_then(|b| b.top)).flatten()
                    })
                } else {
                    None
                };
                resolve_edge(above, below, default_style).to_stroke_kind()
            };

            match (active, stroke) {
                (Some((_, cur)), Some(next)) if cur == next => {}
                (Some((start_c, cur)), next) => {
                    lines_out.push(SheetLine {
                        from: xform.point([grid.xs[start_c], y]),
                        to: xform.point([grid.xs[c], y]),
                        element: cur.element(),
                        stroke: cur,
                        width_mm: template.strokes_mm.width_mm(cur),
                    });
                    active = next.map(|s| (c, s));
                }
                (None, Some(next)) => active = Some((c, next)),
                (None, None) => {}
            }
        }
        if let Some((start_c, cur)) = active {
            lines_out.push(SheetLine {
                from: xform.point([grid.xs[start_c], y]),
                to: xform.point([grid.xs[cols], y]),
                element: cur.element(),
                stroke: cur,
                width_mm: template.strokes_mm.width_mm(cur),
            });
        }
    }

    // Vertical boundaries `c in 0..=cols` across rows `r in 0..rows`.
    for (c, &x) in grid.xs.iter().enumerate() {
        let mut active: Option<(usize, StrokeKind)> = None;
        for r in 0..rows {
            let p0 = xform.point([x, grid.ys[r]]);
            let p1 = xform.point([x, grid.ys[r + 1]]);
            let stroke = if on_frame_edge(p0, p1, frame)
                || (c > 0 && c < cols && owner[r * cols + c - 1].is_some() && owner[r * cols + c - 1] == owner[r * cols + c])
            {
                None
            } else {
                let default_style = if table_tpl.thin_v.iter().any(|rule| rule.col == c && r >= rule.row_start && r < rule.row_end) {
                    BorderStyle::Thin
                } else {
                    BorderStyle::Thick
                };
                let left = if c > 0 {
                    owner[r * cols + c - 1].and_then(|idx| {
                        let cell = &table_tpl.cells[idx];
                        (cell.col + cell.col_span == c).then(|| cell.borders.as_ref().and_then(|b| b.right)).flatten()
                    })
                } else {
                    None
                };
                let right = if c < cols {
                    owner[r * cols + c].and_then(|idx| {
                        let cell = &table_tpl.cells[idx];
                        (cell.col == c).then(|| cell.borders.as_ref().and_then(|b| b.left)).flatten()
                    })
                } else {
                    None
                };
                resolve_edge(left, right, default_style).to_stroke_kind()
            };

            match (active, stroke) {
                (Some((_, cur)), Some(next)) if cur == next => {}
                (Some((start_r, cur)), next) => {
                    lines_out.push(SheetLine {
                        from: xform.point([x, grid.ys[start_r]]),
                        to: xform.point([x, grid.ys[r]]),
                        element: cur.element(),
                        stroke: cur,
                        width_mm: template.strokes_mm.width_mm(cur),
                    });
                    active = next.map(|s| (r, s));
                }
                (None, Some(next)) => active = Some((r, next)),
                (None, None) => {}
            }
        }
        if let Some((start_r, cur)) = active {
            lines_out.push(SheetLine {
                from: xform.point([x, grid.ys[start_r]]),
                to: xform.point([x, grid.ys[rows]]),
                element: cur.element(),
                stroke: cur,
                width_mm: template.strokes_mm.width_mm(cur),
            });
        }
    }
}

/// Settings-driven pagination rule for splitting long tables (e.g. BOMs) across drawing sheets.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct TablePaginationRule {
    pub max_height_mm: Option<f64>,
    pub max_body_rows: Option<usize>,
    pub repeat_header: bool,
    pub continuation_title_block: String,
}

impl TablePaginationRule {
    const DEFAULT_BLOCK: &'static str = "form2a";

    pub fn valid(&self) -> bool {
        self.max_height_mm.is_none_or(|h| h.is_finite() && h > 0.0)
            && self.max_body_rows != Some(0)
            && !self.continuation_title_block.trim().is_empty()
    }
}

impl Default for TablePaginationRule {
    fn default() -> Self {
        Self { max_height_mm: None, max_body_rows: None, repeat_header: true, continuation_title_block: Self::DEFAULT_BLOCK.into() }
    }
}

/// Fit a linked table above the title block and below any top stamps.
/// Continuations keep the sheet format and use the configured continuation title block.
pub fn layout_table_pages(template: &StandardTemplate, spec: &SheetSpec, table: &TableTemplate) -> Result<Vec<TableTemplate>, SheetError> {
    let (_, frame) = sheet_geometry(template, spec)?;
    let first = view_area(template, spec, frame);
    if table.total_width_mm() > first.w {
        return Err(SheetError::InvalidTemplate("table exceeds available sheet width".into()));
    }
    let rule = &template.table_pagination;
    let continuation = SheetSpec { title_block: Some(rule.continuation_title_block.clone()), ..spec.clone() };
    let next = view_area(template, &continuation, frame);
    let pages = paginate_table(table, first.h, next.h, rule)?;
    if pages.len() > 1 && !template.title_blocks.contains_key(&rule.continuation_title_block) {
        return Err(SheetError::UnknownTitleBlock(rule.continuation_title_block.clone()));
    }
    Ok(pages)
}

/// Place one table page at the upper left of the free drawing area.
pub fn append_table(
    sheet: &mut SheetLayout,
    template: &StandardTemplate,
    spec: &SheetSpec,
    table: &TableTemplate,
    props: &BTreeMap<String, String>,
    fonts: &FontStore,
) -> Result<(), SheetError> {
    validate_table("table", table)?;
    let area = view_area(template, spec, sheet.frame);
    if table.total_width_mm() > area.w || table.total_height_mm() > area.h {
        return Err(SheetError::InvalidTemplate("table exceeds available sheet area".into()));
    }
    let xform = BlockTransform::new(StampAnchor::FrameTopLeftInside, 0.0, area, table);
    let effective_props = merge_properties(&[props, &spec.properties]);
    let mut lines = Vec::new();
    let mut texts = Vec::new();
    place_table_block(template, table, xform, sheet.frame, &effective_props, fonts, &mut lines, &mut texts)?;
    sheet.lines.extend(lines);
    sheet.append_texts(texts);
    Ok(())
}

/// Splits `table` top-to-bottom across multiple sheets without breaking `row_span` groups.
/// Repeats the top `table.header_rows` on continuation sheets when `rule.repeat_header` is true.
pub fn paginate_table(
    table: &TableTemplate,
    first_page_height_mm: f64,
    next_page_height_mm: f64,
    rule: &TablePaginationRule,
) -> Result<Vec<TableTemplate>, SheetError> {
    validate_table("table", table)?;
    let rows = table.rows_mm.len();
    let header_rows = table.header_rows;
    if rows <= header_rows {
        if table.total_height_mm() > rule.max_height_mm.map_or(first_page_height_mm, |m| first_page_height_mm.min(m)) {
            return Err(SheetError::InvalidTemplate("table header exceeds available page height".into()));
        }
        return Ok(vec![table.clone()]);
    }
    // Each merged span ties all rows up to its end into one indivisible group.
    let mut ends: Vec<_> = (1..=rows).collect();
    let mut header_cells = Vec::new();
    for cell in &table.cells {
        if cell.row < header_rows && cell.row + cell.row_span > header_rows {
            return Err(SheetError::InvalidTemplate("header cell span crosses into table body".into()));
        }
        if cell.row < header_rows {
            header_cells.push(cell.clone());
        }
        ends[cell.row] = ends[cell.row].max(cell.row + cell.row_span);
    }
    let mut groups = Vec::new();
    let mut start = header_rows;
    let mut end = start;
    for (row, &span_end) in ends.iter().enumerate().skip(header_rows) {
        end = end.max(span_end);
        if row + 1 == end {
            groups.push((start, end));
            start = end;
        }
    }

    // Reuse the span buffer to route cells to their pages in input order.
    let mut page_by_row = ends;
    let mut body_starts = Vec::new();
    let header_h: f64 = table.rows_mm[..header_rows].iter().sum();
    let mut pages = Vec::new();
    let mut group_idx = 0;

    while group_idx < groups.len() {
        let page_idx = pages.len();
        let raw_cap = if page_idx == 0 { first_page_height_mm } else { next_page_height_mm };
        let page_cap = rule.max_height_mm.map_or(raw_cap, |m| raw_cap.min(m));
        let include_header = page_idx == 0 || rule.repeat_header;

        let mut used_h = if include_header { header_h } else { 0.0 };
        let mut body_rows = 0usize;
        let start_group = group_idx;

        while group_idx < groups.len() {
            let (g_start, g_end) = groups[group_idx];
            let next_h = table.rows_mm[g_start..g_end].iter().fold(used_h, |h, row| h + row);
            let g_rows = g_end - g_start;
            let fits_h = next_h <= page_cap;
            let fits_rows = rule.max_body_rows.is_none_or(|limit| body_rows + g_rows <= limit);
            if !fits_h || !fits_rows {
                break;
            }
            used_h = next_h;
            body_rows += g_rows;
            group_idx += 1;
        }

        if group_idx == start_group {
            return Err(SheetError::InvalidTemplate("table row group exceeds available page height".into()));
        }

        let body_start = groups[start_group].0;
        let body_end = groups[group_idx - 1].1;
        page_by_row[body_start..body_end].fill(page_idx);
        body_starts.push(body_start);
        let mut page = slice_table_page(table, include_header, body_start, body_end);
        if include_header {
            page.cells.clone_from(&header_cells);
        }
        pages.push(page);
    }
    for cell in &table.cells {
        if cell.row >= header_rows {
            let idx = page_by_row[cell.row];
            let page = &mut pages[idx];
            let mut moved = cell.clone();
            moved.row = page.header_rows + (cell.row - body_starts[idx]);
            page.cells.push(moved);
        }
    }
    Ok(pages)
}

fn slice_table_page(table: &TableTemplate, include_header: bool, body_start: usize, body_end: usize) -> TableTemplate {
    let header_rows = if include_header { table.header_rows } else { 0 };
    let mut rows_mm = Vec::with_capacity(header_rows + (body_end - body_start));
    if include_header {
        rows_mm.extend_from_slice(&table.rows_mm[..table.header_rows]);
    }
    rows_mm.extend_from_slice(&table.rows_mm[body_start..body_end]);

    let mut thin_h = Vec::new();
    let mut thin_v = Vec::new();

    if include_header {
        for rule in &table.thin_h {
            if rule.row <= table.header_rows {
                thin_h.push(*rule);
            }
        }
        for rule in &table.thin_v {
            let rs = rule.row_start;
            let re = rule.row_end.min(table.header_rows);
            if rs < re {
                thin_v.push(ThinVertical { col: rule.col, row_start: rs, row_end: re });
            }
        }
    }

    for rule in &table.thin_h {
        if rule.row >= body_start && rule.row <= body_end {
            thin_h.push(ThinHorizontal { row: header_rows + (rule.row - body_start), col_start: rule.col_start, col_end: rule.col_end });
        }
    }
    for rule in &table.thin_v {
        let rs = rule.row_start.max(body_start);
        let re = rule.row_end.min(body_end);
        if rs < re {
            thin_v.push(ThinVertical { col: rule.col, row_start: header_rows + (rs - body_start), row_end: header_rows + (re - body_start) });
        }
    }

    TableTemplate { columns_mm: table.columns_mm.clone(), rows_mm, header_rows, thin_h, thin_v, cells: Vec::new() }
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
    fn new(anchor: StampAnchor, rotation_deg: f64, frame: SheetRect, table: &TableTemplate) -> Self {
        let (tw, th) = (table.total_width_mm(), table.total_height_mm());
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

/// Area available for views, after reserving the full horizontal bands used by inside stamps.
pub fn view_area(template: &StandardTemplate, spec: &SheetSpec, frame: SheetRect) -> SheetRect {
    let title = spec.title_block.as_deref().unwrap_or(&template.default_title_block);
    let mut bottom = if title.is_empty() { 0.0 } else { template.title_blocks.get(title).map_or(0.0, TableTemplate::total_height_mm) };
    let mut top: f64 = 0.0;
    for stamp in &template.side_stamps {
        let height = match (stamp.rotation_deg as i32).rem_euclid(360) {
            90 | 270 => stamp.table.total_width_mm(),
            _ => stamp.table.total_height_mm(),
        };
        match stamp.anchor {
            StampAnchor::FrameBottomRightInside => bottom = bottom.max(height),
            StampAnchor::FrameTopLeftInside => top = top.max(height),
            StampAnchor::FrameBottomLeftOutside => {}
        }
    }
    SheetRect { y: frame.y + bottom, h: frame.h - bottom - top, ..frame }
}

/// Rectangles inside `frame` occupied by the title block and inside side stamps.
pub fn reserved_rects(template: &StandardTemplate, spec: &SheetSpec, frame: SheetRect) -> Vec<SheetRect> {
    let mut rects = Vec::new();
    let block_rect = |table: &TableTemplate, anchor: StampAnchor, rotation_deg: f64| {
        let (tw, th) = (table.total_width_mm(), table.total_height_mm());
        let rot = (rotation_deg as i32).rem_euclid(360);
        let (bw, bh) = match rot {
            90 | 270 => (th, tw),
            _ => (tw, th),
        };
        let xform = BlockTransform::new(anchor, rotation_deg, frame, table);
        SheetRect { x: xform.origin[0], y: xform.origin[1], w: bw, h: bh }
    };
    let title = spec.title_block.as_deref().unwrap_or(&template.default_title_block);
    if !title.is_empty()
        && let Some(tb) = template.title_blocks.get(title)
    {
        rects.push(block_rect(tb, StampAnchor::FrameBottomRightInside, 0.0));
    }
    for stamp in &template.side_stamps {
        match stamp.anchor {
            StampAnchor::FrameBottomRightInside | StampAnchor::FrameTopLeftInside => {
                rects.push(block_rect(&stamp.table, stamp.anchor, stamp.rotation_deg));
            }
            StampAnchor::FrameBottomLeftOutside => {}
        }
    }
    rects
}

/// Lays out technical requirement items above the bottom-right title block (GOST 2.316).
pub fn layout_technical_requirements(
    lines: &[String],
    frame: SheetRect,
    title_width_mm: f64,
    view_bottom_y: f64,
    text_style: &TextStyle,
    face: &FontFace,
) -> Vec<PlacedText> {
    let items: Vec<&str> = lines.iter().map(|s| s.trim()).filter(|s| !s.is_empty()).collect();
    if items.is_empty() {
        return Vec::new();
    }
    let single = items.len() == 1;
    let x = frame.x + frame.w - title_width_mm.min(frame.w) + 5.0;
    let y0 = view_bottom_y + 10.0;
    let step = 1.5 * text_style.height_mm;
    let count = items.len();
    items
        .into_iter()
        .enumerate()
        .map(|(index, item)| {
            let formatted =
                if single || item.starts_with(|c: char| c.is_ascii_digit() || c == '*') { item.to_string() } else { format!("{} {item}", index + 1) };
            let width_mm = face.measure_width_mm(&formatted, text_style.height_mm, text_style.width_factor);
            let y = y0 + (count - 1 - index) as f64 * step;
            PlacedText {
                element: DrawingElement::Text,
                text: formatted,
                anchor: [x, y],
                width_mm,
                style: text_style.clone(),
                align: Align::Left,
                compressed: false,
            }
        })
        .collect()
}

fn compute_sheet_hash(
    format: &str,
    size_mm: [f64; 2],
    origin_x_mm: f64,
    frame: SheetRect,
    lines: &[SheetLine],
    texts: &[PlacedText],
    colors: &BTreeMap<DrawingElement, [u8; 3]>,
) -> [u8; 32] {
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
        h.update(&[u8::from(t.style.bold)]);
    }
    // Preserve legacy hashes for drawings with the original all-black palette.
    for (&element, color) in colors {
        if *color != [0; 3] {
            h.update(LayerAssignments::field_key(element).as_bytes());
            h.update(color);
        }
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
        let value = crate::standard_files::built_in_eskd().unwrap();
        let template: StandardTemplate = serde_json::from_value(value).unwrap();
        template.validate().unwrap();
        template
    }

    fn bundled_fonts() -> FontStore {
        FontStore::load_dirs(&[repo_root().join("fonts")]).unwrap()
    }

    #[test]
    fn view_gap_defaults_to_ten_and_rejects_negative() {
        let mut value = crate::standard_files::built_in_eskd().unwrap();
        assert_eq!(value["view_gap_mm"], 10.0);
        value.as_object_mut().unwrap().remove("view_gap_mm");
        let mut template: StandardTemplate = serde_json::from_value(value).unwrap();
        assert_eq!(template.view_gap_mm, 10.0);
        template.view_gap_mm = -1.0;
        assert!(template.validate().unwrap_err().to_string().contains("view_gap_mm"));
        template.view_gap_mm = f64::NAN;
        assert!(template.validate().is_err());
        template.view_gap_mm = 0.0;
        template.validate().unwrap();
    }

    #[test]
    fn standard_tables_round_trip_and_validate_their_grid() {
        let mut standard = eskd_template();
        assert!(standard.tables.is_empty());
        assert!(serde_json::to_value(&standard).unwrap().get("tables").is_none());
        standard.tables.insert("Bends".into(), standard.title_blocks["form1"].clone());
        let encoded = serde_json::to_string(&standard).unwrap();
        assert_eq!(StandardTemplate::from_json(&encoded).unwrap(), standard);
        standard.tables.get_mut("Bends").unwrap().columns_mm.clear();
        assert!(standard.validate().unwrap_err().to_string().contains("Bends"));
    }

    #[test]
    fn hatch_style_defaults_round_trips_and_validates_limits() {
        let defaults = HatchStyle::default();
        assert_eq!(defaults, HatchStyle { angle_deg: 45.0, step_mm: 2.5, narrow_fill_mm: 2.0, text_gap_mm: 1.0 });
        assert_eq!(serde_json::from_str::<HatchStyle>("{}").unwrap(), defaults);
        assert!(serde_json::from_str::<HatchStyle>(r#"{"angle_deg":30,"extra":1}"#).is_err());

        let mut value = crate::standard_files::built_in_eskd().unwrap();
        assert_eq!(value["hatch"], serde_json::json!({"angle_deg":45.0,"step_mm":2.5,"narrow_fill_mm":2.0,"text_gap_mm":1.0}));
        value.as_object_mut().unwrap().remove("hatch");
        let legacy = StandardTemplate::from_json(&value.to_string()).unwrap();
        assert_eq!(legacy.hatch, defaults);
        let encoded = serde_json::to_string(&legacy).unwrap();
        assert_eq!(StandardTemplate::from_json(&encoded).unwrap(), legacy);
        value["hatch"] = serde_json::json!({"angle_deg":45.0,"unknown":1});
        assert!(StandardTemplate::from_json(&value.to_string()).is_err());

        let mut invalid = legacy.clone();
        invalid.hatch.step_mm = 0.5;
        let message = invalid.validate().unwrap_err().to_string();
        assert!(message.contains("hatch"), "{message}");

        let mut style = HatchStyle { angle_deg: 30.0, step_mm: 4.0, narrow_fill_mm: 1.5, text_gap_mm: 0.5 };
        assert_eq!(serde_json::from_str::<HatchStyle>(&serde_json::to_string(&style).unwrap()).unwrap(), style);

        for angle in [-89.0, -1.0, 1.0, 89.0] {
            style.angle_deg = angle;
            assert!(style.valid(), "angle {angle}");
        }
        for angle in [0.0, -0.0, 90.0, -90.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            style.angle_deg = angle;
            assert!(!style.valid(), "angle {angle}");
        }
        style.angle_deg = 45.0;
        for step in [1.0, 10.0] {
            style.step_mm = step;
            assert!(style.valid(), "step {step}");
        }
        for step in [0.999, 10.001, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            style.step_mm = step;
            assert!(!style.valid(), "step {step}");
        }
        style.step_mm = 2.5;
        for narrow in [0.0, 5.0] {
            style.narrow_fill_mm = narrow;
            assert!(style.valid(), "narrow {narrow}");
        }
        for narrow in [-0.001, 5.001, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            style.narrow_fill_mm = narrow;
            assert!(!style.valid(), "narrow {narrow}");
        }
        style.narrow_fill_mm = 2.0;
        for gap in [0.0, 5.0] {
            style.text_gap_mm = gap;
            assert!(style.valid(), "gap {gap}");
        }
        for gap in [-0.001, 5.001, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            style.text_gap_mm = gap;
            assert!(!style.valid(), "gap {gap}");
        }
        style.text_gap_mm = 1.0;
        assert!(style.valid());
        let eskd = eskd_template();
        assert_eq!(eskd.hatch, defaults);
    }

    #[test]
    fn section_mark_style_defaults_round_trips_and_validates_limits() {
        let defaults = SectionMarkStyle::default();
        assert_eq!(
            defaults,
            SectionMarkStyle {
                stroke_length_mm: 10.0,
                stroke_width_factor: 1.5,
                offset_mm: 2.5,
                arrow_length_mm: 5.0,
                arrow_width_mm: 1.5,
                arrow_stem_mm: 5.0,
                letter_height_factor: 2.0,
                alphabet: "АБВГДЕЁЖЗИЙКЛМНОПРСТУФХЦЧШЩЪЫЬЭЮЯ".into(),
                excluded_letters: "ЙОХЪЫЬ".into(),
            }
        );
        assert_eq!(defaults.allowed_letters().into_iter().collect::<String>(), "АБВГДЕЁЖЗИКЛМНПРСТУФЦЧШЩЭЮЯ");
        assert_eq!(serde_json::from_str::<SectionMarkStyle>("{}").unwrap(), defaults);
        assert!(serde_json::from_str::<SectionMarkStyle>(r#"{"offset_mm":2,"extra":1}"#).is_err());
        // Older standards without alphabet/excluded letters receive the ESKD defaults.
        let legacy_section = serde_json::from_str::<SectionMarkStyle>(
            r#"{"stroke_length_mm":12,"stroke_width_factor":1.5,"offset_mm":2.5,"arrow_length_mm":5,"arrow_width_mm":1.5,"arrow_stem_mm":5,"letter_height_factor":2}"#,
        )
        .unwrap();
        assert_eq!(
            (legacy_section.alphabet.as_str(), legacy_section.excluded_letters.as_str()),
            (defaults.alphabet.as_str(), defaults.excluded_letters.as_str())
        );

        let mut value = crate::standard_files::built_in_eskd().unwrap();
        assert_eq!(
            value["section_mark"],
            serde_json::json!({
                "stroke_length_mm":10.0,"stroke_width_factor":1.5,"offset_mm":2.5,
                "arrow_length_mm":5.0,"arrow_width_mm":1.5,"arrow_stem_mm":5.0,"letter_height_factor":2.0,
                "alphabet":"АБВГДЕЁЖЗИЙКЛМНОПРСТУФХЦЧШЩЪЫЬЭЮЯ","excluded_letters":"ЙОХЪЫЬ"
            })
        );
        value.as_object_mut().unwrap().remove("section_mark");
        let legacy = StandardTemplate::from_json(&value.to_string()).unwrap();
        assert_eq!(legacy.section_mark, defaults);
        let encoded = serde_json::to_string(&legacy).unwrap();
        assert_eq!(StandardTemplate::from_json(&encoded).unwrap(), legacy);
        value["section_mark"] = serde_json::json!({"offset_mm":2.5,"unknown":1});
        assert!(StandardTemplate::from_json(&value.to_string()).is_err());

        let mut invalid = legacy.clone();
        invalid.section_mark.stroke_length_mm = 7.9;
        let message = invalid.validate().unwrap_err().to_string();
        assert!(message.contains("section mark"), "{message}");
        invalid = legacy.clone();
        invalid.section_mark.offset_mm = 10.1;
        assert!(invalid.validate().is_err());

        let mut style = SectionMarkStyle { stroke_length_mm: 15.0, offset_mm: 3.0, ..defaults.clone() };
        assert_eq!(serde_json::from_str::<SectionMarkStyle>(&serde_json::to_string(&style).unwrap()).unwrap(), style);
        for length in [8.0, 20.0] {
            style.stroke_length_mm = length;
            assert!(style.valid(), "length {length}");
        }
        for length in [7.999, 20.001, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            style.stroke_length_mm = length;
            assert!(!style.valid(), "length {length}");
        }
        style.stroke_length_mm = 20.0;
        for offset in [0.0, 10.0] {
            style.offset_mm = offset;
            assert!(style.valid(), "offset {offset}");
        }
        for offset in [-0.001, 10.001, f64::NAN, f64::INFINITY] {
            style.offset_mm = offset;
            assert!(!style.valid(), "offset {offset}");
        }
        // The arrow tip sits offset_mm inward from the outer stroke end, so the offset must leave
        // stroke material: an offset at or past the stroke length is rejected.
        style.stroke_length_mm = 10.0;
        for (length, offset) in [(10.0, 10.0), (8.0, 8.0), (8.0, 9.0), (20.0, 20.0)] {
            style.stroke_length_mm = length;
            style.offset_mm = offset;
            assert!(!style.valid(), "offset {offset} >= length {length}");
        }
        style.stroke_length_mm = 10.0;
        style.offset_mm = 9.999;
        assert!(style.valid(), "offset just below the stroke length");
        for field in 0..5 {
            let mut bad = defaults.clone();
            match field {
                0 => bad.stroke_width_factor = 0.0,
                1 => bad.arrow_length_mm = 0.0,
                2 => bad.arrow_width_mm = -1.0,
                3 => bad.arrow_stem_mm = f64::NAN,
                _ => bad.letter_height_factor = f64::NAN,
            }
            assert!(!bad.valid(), "field {field}");
        }
        // Alphabet and exclusions: uppercase unique letters; an excluded letter may be absent
        // from the alphabet (it simply has no effect); an empty exclusion list is allowed.
        let mut custom = defaults.clone();
        custom.alphabet = "ABCDEFGHIJKLMNOPQRSTUVWXYZ".into();
        custom.excluded_letters = "IOQXZ".into();
        assert!(custom.valid());
        assert_eq!(custom.allowed_letters().into_iter().collect::<String>(), "ABCDEFGHJKLMNPRSTUVWY");
        custom.excluded_letters = String::new();
        assert!(custom.valid());
        custom.excluded_letters = "IOQXZI".into();
        assert!(!custom.valid(), "duplicate excluded letter");
        custom.excluded_letters = "i".into();
        assert!(!custom.valid(), "lowercase excluded letter");
        custom.excluded_letters = "1".into();
        assert!(!custom.valid(), "non-letter excluded character");
        custom.excluded_letters = "Ё".into();
        assert!(custom.valid(), "an excluded letter absent from the alphabet is allowed");
        for bad_alphabet in ["", "ABCDA", "ABC1", "AB C", "ABc", "AB-"] {
            let mut bad = defaults.clone();
            bad.alphabet = bad_alphabet.into();
            assert!(!bad.valid(), "alphabet {bad_alphabet:?}");
        }
        let mut all_excluded = defaults.clone();
        all_excluded.excluded_letters = all_excluded.alphabet.clone();
        assert!(!all_excluded.valid(), "all letters excluded leaves none");
        let eskd = eskd_template();
        assert_eq!(eskd.section_mark, defaults);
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
            let frame_lines: Vec<_> = laid.lines.iter().filter(|line| on_frame_edge(line.from, line.to, laid.frame)).collect();
            assert_eq!(frame_lines.len(), 4, "{form}: each frame edge must be drawn only once");
            assert!(frame_lines.iter().all(|line| line.stroke == StrokeKind::Thick && line.width_mm == tpl.strokes_mm.thick));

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
    fn form1_uses_thin_lines_in_the_revision_grid_and_litera_cells() {
        let template = eskd_template();
        let fonts = bundled_fonts();
        let spec = SheetSpec { format: "A3".into(), orientation: None, title_block: None, gap_mm: None, properties: BTreeMap::new() };
        let sheet = layout_sheet(&template, &spec, &BTreeMap::new(), &fonts, 0.0).unwrap();
        let has_line = |from, to, stroke| sheet.lines.iter().any(|line| line.from == from && line.to == to && line.stroke == stroke);
        assert!(has_line([230.0, 45.0], [295.0, 45.0], StrokeKind::Thin));
        assert!(has_line([295.0, 45.0], [415.0, 45.0], StrokeKind::Thick));
        assert!(has_line([230.0, 20.0], [295.0, 20.0], StrokeKind::Thin));
        assert!(has_line([295.0, 20.0], [415.0, 20.0], StrokeKind::Thick));
        assert!(has_line([370.0, 40.0], [370.0, 25.0], StrokeKind::Thin));
        assert!(has_line([375.0, 40.0], [375.0, 25.0], StrokeKind::Thin));
        assert!(has_line([385.0, 25.0], [385.0, 20.0], StrokeKind::Thin));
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
        assert_eq!(desig.style.width_factor, tpl.text.min_width_factor);
        let cell = tpl.title_blocks["form1"].cells.iter().find(|cell| cell.text == "{designation}").unwrap();
        assert!(desig.style.height_mm < cell.height_mm.unwrap());
        assert!(desig.anchor[0] + desig.width_mm <= laid.frame.x + laid.frame.w - mcadr_table::PAD + 1e-9);
    }

    #[test]
    fn fits_mixed_material_text_at_its_fraction_minimum_width() {
        let fonts = bundled_fonts();
        let style = TextStyle::gost(3.5).with_min_width_factor(0.65);
        let face = fonts.resolve_style(&style).unwrap();
        let material = [Piece::Text("Лист ".into()), Piece::Fraction { over: "А".into(), under: "Б".into() }];
        let layout_width = |style: &TextStyle| {
            let cell = mcadr_table::Rect { x: 0.0, y: 0.0, w: 100.0, h: 10.0 };
            let line = place(&material, cell, style.height_mm, &|text, height| face.measure_width_mm(text, height, style.width_factor));
            let last = line.boxes.last().unwrap().rect;
            last.x + last.w - mcadr_table::PAD
        };
        let minimum = layout_width(&style.clone().with_width_factor(0.65));
        for target in [minimum * 0.8, (minimum + layout_width(&style)) / 2.0] {
            let fitted = fit_cell_text(face, &material, style.clone(), target).unwrap();
            assert!((layout_width(&fitted) - target).abs() < 1e-8);
            if target < minimum {
                assert_eq!(fitted.width_factor, 0.65);
                assert!(fitted.height_mm < style.height_mm);
            } else {
                assert!(fitted.width_factor > 0.65);
                assert_eq!(fitted.height_mm, style.height_mm);
            }
        }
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

    #[test]
    fn technical_requirements_format_single_and_numbered_items_above_title_block() {
        let fonts = FontStore::load_dirs(&[repo_root().join("fonts")]).unwrap();
        let style = TextStyle::gost(3.5);
        let face = fonts.resolve_style(&style).unwrap();
        let frame = SheetRect { x: 20.0, y: 5.0, w: 185.0, h: 287.0 };

        let single = layout_technical_requirements(&["Неуказанные радиусы 4 мм".into()], frame, 185.0, 60.0, &style, face);
        assert_eq!(single.len(), 1);
        assert_eq!(single[0].text, "Неуказанные радиусы 4 мм");
        assert_eq!(single[0].anchor, [25.0, 70.0]);

        let multi =
            layout_technical_requirements(&["Неуказанные радиусы 4 мм".into(), "* Размеры для справок.".into()], frame, 185.0, 60.0, &style, face);
        assert_eq!(multi.len(), 2);
        assert_eq!(multi[0].text, "1 Неуказанные радиусы 4 мм");
        assert_eq!(multi[1].text, "* Размеры для справок.");
        assert!(multi[0].anchor[1] > multi[1].anchor[1]);
        assert_eq!(multi[1].anchor[1], 70.0);
    }

    #[test]
    fn cell_borders_apply_style_weights_none_and_adjacent_priority() {
        let mut tpl = eskd_template();
        let fonts = bundled_fonts();
        let table = TableTemplate {
            columns_mm: vec![20.0, 20.0],
            rows_mm: vec![10.0, 10.0],
            header_rows: 0,
            thin_h: Vec::new(),
            thin_v: Vec::new(),
            cells: vec![
                CellTemplate {
                    row: 0,
                    col: 0,
                    row_span: 1,
                    col_span: 1,
                    text: "A".into(),
                    rich: None,
                    borders: Some(CellBorders { top: None, bottom: Some(BorderStyle::None), left: None, right: Some(BorderStyle::Thin) }),
                    height_mm: None,
                    slant: None,
                    bold: None,
                    width_factor: None,
                    min_width_factor: None,
                    align: Align::Center,
                    angle_deg: 0.0,
                },
                CellTemplate {
                    row: 0,
                    col: 1,
                    row_span: 1,
                    col_span: 1,
                    text: "B".into(),
                    rich: None,
                    borders: Some(CellBorders { top: None, bottom: None, left: Some(BorderStyle::Thick), right: None }),
                    height_mm: None,
                    slant: None,
                    bold: None,
                    width_factor: None,
                    min_width_factor: None,
                    align: Align::Center,
                    angle_deg: 0.0,
                },
            ],
        };
        tpl.title_blocks.insert("custom_borders".into(), table);
        let spec = SheetSpec {
            format: "A4".into(),
            orientation: None,
            title_block: Some("custom_borders".into()),
            gap_mm: None,
            properties: BTreeMap::new(),
        };
        let sheet = layout_sheet(&tpl, &spec, &BTreeMap::new(), &fonts, 0.0).unwrap();

        let bottom_y = sheet.frame.y + 10.0;
        let left_x = sheet.frame.x + sheet.frame.w - 40.0;
        let mid_x = left_x + 20.0;
        // (0,0) bottom border is None -> omitted between left_x and mid_x.
        assert!(!sheet.lines.iter().any(|l| l.from == [left_x, bottom_y] && l.to == [mid_x, bottom_y]));
        // Adjacent edge between (0,0) right=Thin and (0,1) left=Thick resolves to Thick
        // and merges with row 1's Thick divider along `mid_x`.
        assert!(
            sheet.lines.iter().any(|l| l.from == [mid_x, sheet.frame.y + 20.0] && l.to == [mid_x, sheet.frame.y] && l.stroke == StrokeKind::Thick)
        );
    }

    #[test]
    fn rich_text_cell_lays_out_and_exports_to_pdf() {
        use crate::rich_text::{InlineStyle, RichText, TextSpan};
        let mut tpl = eskd_template();
        let fonts = bundled_fonts();
        let rich = RichText {
            lines: vec![vec![
                TextSpan::Text { text: "Лист ".into(), style: InlineStyle::default() },
                TextSpan::Fraction { over: "Б-ПН-{t}".into(), under: "08пс".into(), bar: true, style: InlineStyle::default() },
                TextSpan::Text { text: " ⌀20".into(), style: InlineStyle::default() },
                TextSpan::Fraction { over: "+0,1".into(), under: "-0,05".into(), bar: false, style: InlineStyle::default() },
            ]],
        };
        let mut tb = tpl.title_blocks["form1"].clone();
        tb.cells.push(CellTemplate {
            row: 0,
            col: 5,
            row_span: 1,
            col_span: 1,
            text: String::new(),
            rich: Some(rich),
            borders: None,
            height_mm: Some(3.5),
            slant: None,
            bold: None,
            width_factor: None,
            min_width_factor: None,
            align: Align::Left,
            angle_deg: 0.0,
        });
        tpl.title_blocks.insert("rich_form".into(), tb);
        let props = BTreeMap::from([("t".into(), "2,0".into())]);
        let spec =
            SheetSpec { format: "A4".into(), orientation: None, title_block: Some("rich_form".into()), gap_mm: None, properties: BTreeMap::new() };
        let laid = layout_sheet(&tpl, &spec, &props, &fonts, 0.0).unwrap();
        assert!(laid.texts.iter().any(|t| t.text == "Б-ПН-2,0"));
        assert!(laid.texts.iter().any(|t| t.text == "+0,1"));
        assert!(laid.texts.iter().any(|t| t.text == "-0,05"));
        let pdf = crate::pdf::export(&[crate::pdf::Page { sheet: &laid, strokes: &[] }], &fonts).unwrap();
        assert!(pdf.starts_with(b"%PDF-"));
    }

    #[test]
    fn paginate_table_splits_250_rows_across_20_plus_sheets_keeping_header_and_spans() {
        let tpl = eskd_template();
        let fonts = bundled_fonts();
        let mut rows_mm = vec![7.0, 8.0];
        let mut cells = vec![
            CellTemplate {
                row: 0,
                col: 0,
                row_span: 2,
                col_span: 1,
                text: "Поз.".into(),
                rich: None,
                borders: None,
                height_mm: None,
                slant: None,
                bold: None,
                width_factor: None,
                min_width_factor: None,
                align: Align::Center,
                angle_deg: 0.0,
            },
            CellTemplate {
                row: 0,
                col: 1,
                row_span: 1,
                col_span: 1,
                text: "Наименование".into(),
                rich: None,
                borders: None,
                height_mm: None,
                slant: None,
                bold: None,
                width_factor: None,
                min_width_factor: None,
                align: Align::Center,
                angle_deg: 0.0,
            },
        ];
        // Add 250 body rows, including a 2-row merged group at rows 12..14.
        for i in 0..250 {
            rows_mm.push(8.0);
            let row = 2 + i;
            if i == 10 {
                cells.push(CellTemplate {
                    row,
                    col: 0,
                    row_span: 2,
                    col_span: 1,
                    text: "11-12".into(),
                    rich: None,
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
            cells.push(CellTemplate {
                row,
                col: 1,
                row_span: 1,
                col_span: 1,
                text: format!("Деталь {}", i + 1),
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
        }
        let table = TableTemplate {
            columns_mm: vec![20.0, 80.0],
            rows_mm,
            header_rows: 2,
            thin_h: vec![ThinHorizontal { row: 1, col_start: 1, col_end: 2 }],
            thin_v: Vec::new(),
            cells,
        };
        let rule = TablePaginationRule::default();
        // First page smaller (e.g. above form1: 15mm header + 80mm = 10 body rows),
        // continuation pages larger (e.g. above form2a: 15mm header + 96mm = 12 body rows).
        let pages = paginate_table(&table, 95.0, 111.0, &rule).unwrap();
        assert!(pages.len() >= 20, "expected 20+ pages, got {}", pages.len());
        assert_eq!(pages[0].header_rows, 2);
        assert_eq!(pages[1].header_rows, 2);
        // Header is repeated on continuation pages.
        assert!(pages[1].cells.iter().any(|c| c.row == 0 && c.text == "Поз."));
        // Merged 2-row body cell "11-12" must stay intact on a single page.
        assert!(pages.iter().any(|p| p.cells.iter().any(|c| c.text == "11-12" && c.row_span == 2)));

        let spec = SheetSpec { format: "A4".into(), orientation: None, title_block: Some("form1".into()), gap_mm: None, properties: BTreeMap::new() };
        let pages = layout_table_pages(&tpl, &spec, &table).unwrap();
        assert!(pages[0].rows_mm.len() < pages[1].rows_mm.len());
        assert_eq!(pages.iter().map(|p| p.rows_mm.len() - p.header_rows).sum::<usize>(), 250);
        let draw = |spec: &SheetSpec, index: usize| {
            let mut sheet = layout_sheet(&tpl, spec, &BTreeMap::new(), &fonts, 210.0 * index as f64).unwrap();
            let area = view_area(&tpl, spec, sheet.frame);
            let hash = sheet.hash;
            let start = sheet.texts.len();
            append_table(&mut sheet, &tpl, spec, &pages[index], &BTreeMap::new(), &fonts).unwrap();
            assert_ne!(sheet.hash, hash);
            let texts = &sheet.texts[start..];
            assert_eq!(texts[0].text, "Поз.");
            assert!(texts.iter().all(|t| t.anchor[0] >= area.x && t.anchor[1] >= area.y && t.anchor[1] <= area.y + area.h));
            sheet
        };
        let l1 = draw(&spec, 0);
        let l2 = draw(&SheetSpec { title_block: Some(rule.continuation_title_block), ..spec.clone() }, 1);
        let mut invalid = table;
        invalid.columns_mm[0] = 200.0;
        assert!(layout_table_pages(&tpl, &spec, &invalid).is_err());
        invalid.columns_mm[0] = 20.0;
        invalid.rows_mm[0] = 300.0;
        invalid.header_rows = invalid.rows_mm.len();
        assert!(layout_table_pages(&tpl, &spec, &invalid).is_err());
        let pdf =
            crate::pdf::export(&[crate::pdf::Page { sheet: &l1, strokes: &[] }, crate::pdf::Page { sheet: &l2, strokes: &[] }], &fonts).unwrap();
        assert!(pdf.starts_with(b"%PDF-"));
    }

    #[test]
    fn rotated_cell_text_lays_out_vertically_and_exports_to_pdf() {
        let mut tpl = eskd_template();
        let fonts = bundled_fonts();
        let table = TableTemplate {
            columns_mm: vec![8.0, 50.0],
            rows_mm: vec![25.0],
            header_rows: 1,
            thin_h: Vec::new(),
            thin_v: Vec::new(),
            cells: vec![
                CellTemplate {
                    row: 0,
                    col: 0,
                    row_span: 1,
                    col_span: 1,
                    text: "Поз.".into(),
                    rich: None,
                    borders: None,
                    height_mm: Some(3.5),
                    slant: None,
                    bold: None,
                    width_factor: None,
                    min_width_factor: None,
                    align: Align::Center,
                    angle_deg: 90.0,
                },
                CellTemplate {
                    row: 0,
                    col: 1,
                    row_span: 1,
                    col_span: 1,
                    text: "Наименование".into(),
                    rich: None,
                    borders: None,
                    height_mm: Some(3.5),
                    slant: None,
                    bold: None,
                    width_factor: Some(0.8),
                    min_width_factor: Some(0.6),
                    align: Align::Center,
                    angle_deg: 0.0,
                },
            ],
        };
        tpl.title_blocks.insert("spec_header".into(), table);
        let spec =
            SheetSpec { format: "A4".into(), orientation: None, title_block: Some("spec_header".into()), gap_mm: None, properties: BTreeMap::new() };
        let laid = layout_sheet(&tpl, &spec, &BTreeMap::new(), &fonts, 0.0).unwrap();
        let pos = laid.texts.iter().find(|t| t.text == "Поз.").unwrap();
        assert_eq!(pos.style.angle_deg, 90.0);
        assert_eq!(pos.style.height_mm, 3.5);
        assert!(!pos.compressed);
        let name = laid.texts.iter().find(|t| t.text == "Наименование").unwrap();
        assert_eq!(name.style.width_factor, 0.8);
        let pdf = crate::pdf::export(&[crate::pdf::Page { sheet: &laid, strokes: &[] }], &fonts).unwrap();
        assert!(pdf.starts_with(b"%PDF-"));
    }

    #[test]
    fn legacy_spacing_and_precision_can_be_overridden_without_changing_measurements() {
        let mut d: DimensionStyle = serde_json::from_str("{}").unwrap();
        let eskd = eskd_template();
        assert_eq!(d, eskd.dimensions);
        assert_eq!(eskd.table_pagination, TablePaginationRule::default());
        assert_eq!((d.first_offset(), d.spacing_mm, d.extension(3.5), d.stagger_gap(3.5)), (10., 7., 1.75, 10.5));
        assert_eq!(d.format_length(10.126), "10,13");
        d.rounding_mm = Some(0.25);
        assert_eq!(d.format_length(10.126), "10,25");
        d.decimals = 0;
        assert_eq!(d.format_length(100.0), "100");
        d.rounding_mm = Some(0.);
        assert!(!d.valid_rules());
        for invalid in
            [r#"{"decimals":7}"#, r#"{"spacing_mm":0}"#, r#"{"leader_angle_deg":30}"#, r#"{"leader_angle_deg":90}"#, r#"{"text_gap_mm":-1}"#]
        {
            assert!(!serde_json::from_str::<DimensionStyle>(invalid).unwrap().valid_rules());
        }
        assert_eq!(DimensionStyle { first_offset_mm: 5.0, ..Default::default() }.first_offset(), 5.0);
        assert!((DimensionStyle::default().arrow_angle_deg() - 22.619864948).abs() < 1e-6);
        assert!(!serde_json::from_str::<DimensionStyle>(r#"{"extension_gap_mm":-0.1}"#).unwrap().valid_rules());
        assert!(!serde_json::from_str::<DimensionStyle>(r#"{"outside_arrow_tail_mm":-1}"#).unwrap().valid_rules());
        assert!(!serde_json::from_str::<DimensionStyle>(r#"{"broken_past_center_mm":0}"#).unwrap().valid_rules());
        assert!(!serde_json::from_str::<DimensionStyle>(r#"{"dot_diameter_mm":0}"#).unwrap().valid_rules());
        let leaders: LeaderStyle = serde_json::from_str("{}").unwrap();
        assert_eq!(leaders, eskd.leaders);
        assert!(leaders.valid());
        assert!(!serde_json::from_str::<LeaderStyle>(r#"{"text_gap_mm":0}"#).unwrap().valid());
        assert!(!serde_json::from_str::<LeaderStyle>(r#"{"min_shelf_length_mm":-1}"#).unwrap().valid());
        assert!(!serde_json::from_str::<LeaderStyle>(r#"{"dot_diameter_mm":0}"#).unwrap().valid());
        let mut template = eskd_template();
        template.table_pagination.max_body_rows = Some(0);
        assert!(template.validate().is_err());
        template.table_pagination.max_body_rows = None;
        template.table_pagination.continuation_title_block = "missing".into();
        assert!(template.validate().is_err());
    }

    #[test]
    fn sheet_hash_tracks_the_resolved_palette() {
        let mut template = eskd_template();
        let fonts = bundled_fonts();
        let spec = SheetSpec { format: "A4".into(), orientation: None, title_block: None, gap_mm: None, properties: BTreeMap::new() };
        let layout = |tpl: &StandardTemplate| layout_sheet(tpl, &spec, &BTreeMap::new(), &fonts, 0.0).unwrap();
        let black = layout(&template);
        template.layers.get_mut("Размеры").unwrap().color = "#0000ff".into();
        let mut blue = layout(&template);
        assert_eq!(blue.color(DrawingElement::DimensionLine), [0, 0, 255]);
        assert_ne!(black.hash, blue.hash);
        let hash = blue.hash;
        blue.append_texts(Vec::new());
        assert_eq!(blue.hash, hash);
    }

    #[test]
    fn layers_validate_styles_and_assignments() {
        let base = eskd_template();
        assert!(base.validate().is_ok());
        assert_eq!(base.layer_for(DrawingElement::DimensionLine).map(|l| l.color.as_str()), Some("#000000"));

        let mut bad_color = base.clone();
        bad_color.layers.get_mut("Размеры").unwrap().color = "blue".into();
        assert!(bad_color.validate().is_err());

        let mut bad_line = base.clone();
        bad_line.layers.get_mut("Размеры").unwrap().line_type = "zigzag".into();
        assert!(bad_line.validate().is_err());

        let mut bad_width = base.clone();
        bad_width.layers.get_mut("Размеры").unwrap().width_mm = 0.0;
        assert!(bad_width.validate().is_err());

        let mut empty_name = base.clone();
        empty_name.layers.insert(" ".into(), LayerStyle { color: "#000000".into(), line_type: "solid".into(), width_mm: 0.35 });
        assert!(empty_name.validate().is_err());

        let mut missing_target = base;
        missing_target.layer_assignments.dimension_text = "Несуществующий".into();
        assert!(missing_target.validate().is_err());
    }
}
