//! Rich text model, special symbol catalog and deterministic layout shared by text and table editors.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::font::{FontStore, Slant, TextStyle};
use crate::sheet::{Align, DrawingElement, PlacedText, SheetError, SheetLine, StrokeKind, substitute_placeholders};

/// Optional inline overrides over a cell or paragraph [`TextStyle`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct InlineStyle {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height_mm: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slant: Option<Slant>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bold: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width_factor: Option<f64>,
}

impl InlineStyle {
    pub fn is_default(&self) -> bool {
        self.font.is_none() && self.height_mm.is_none() && self.slant.is_none() && self.bold.is_none() && self.width_factor.is_none()
    }

    pub fn resolve(&self, base: &TextStyle) -> TextStyle {
        TextStyle {
            font: self.font.clone().unwrap_or_else(|| base.font.clone()),
            slant: self.slant.unwrap_or(base.slant),
            bold: self.bold.unwrap_or(base.bold),
            height_mm: self.height_mm.unwrap_or(base.height_mm),
            width_factor: self.width_factor.unwrap_or(base.width_factor),
            min_width_factor: base.min_width_factor,
            angle_deg: base.angle_deg,
        }
    }
}

fn default_true() -> bool {
    true
}

/// An inline element inside a [`RichText`] line.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TextSpan {
    Text {
        text: String,
        #[serde(default, skip_serializing_if = "InlineStyle::is_default")]
        style: InlineStyle,
    },
    Field {
        key: String,
        #[serde(default, skip_serializing_if = "InlineStyle::is_default")]
        style: InlineStyle,
    },
    /// Two-level stacked expression: `bar: true` draws a fraction bar (e.g. GOST material),
    /// `bar: false` stacks upper/lower tolerances without a bar.
    Fraction {
        over: String,
        under: String,
        #[serde(default = "default_true")]
        bar: bool,
        #[serde(default, skip_serializing_if = "InlineStyle::is_default")]
        style: InlineStyle,
    },
    Subscript {
        text: String,
        #[serde(default, skip_serializing_if = "InlineStyle::is_default")]
        style: InlineStyle,
    },
    Superscript {
        text: String,
        #[serde(default, skip_serializing_if = "InlineStyle::is_default")]
        style: InlineStyle,
    },
}

impl TextSpan {
    fn is_empty(&self) -> bool {
        match self {
            Self::Text { text, .. } | Self::Subscript { text, .. } | Self::Superscript { text, .. } => text.is_empty(),
            Self::Field { key, .. } => key.is_empty(),
            Self::Fraction { over, under, .. } => over.is_empty() && under.is_empty(),
        }
    }

    fn resolve_fields(&self, props: &BTreeMap<String, String>) -> Self {
        match self {
            Self::Text { text, style } => Self::Text { text: substitute_placeholders(text, props), style: style.clone() },
            Self::Field { key, style } => Self::Text { text: props.get(key).cloned().unwrap_or_default(), style: style.clone() },
            Self::Fraction { over, under, bar, style } => Self::Fraction {
                over: substitute_placeholders(over, props),
                under: substitute_placeholders(under, props),
                bar: *bar,
                style: style.clone(),
            },
            Self::Subscript { text, style } => Self::Subscript { text: substitute_placeholders(text, props), style: style.clone() },
            Self::Superscript { text, style } => Self::Superscript { text: substitute_placeholders(text, props), style: style.clone() },
        }
    }
}

/// Multi-line rich text with mixed inline styles, fractions, tolerances, subscripts/superscripts
/// and dynamic document/part fields.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct RichText {
    pub lines: Vec<Vec<TextSpan>>,
}

impl RichText {
    pub fn is_empty(&self) -> bool {
        self.lines.iter().all(|line| line.iter().all(TextSpan::is_empty))
    }

    /// Parses legacy cell strings (`\n`, `[over | under]`, `{field}`) into structured [`RichText`].
    pub fn from_legacy_text(text: &str) -> Self {
        let mut lines = Vec::new();
        for raw_line in text.split('\n') {
            let mut spans = Vec::new();
            for piece in mcadr_table::pieces(raw_line) {
                match piece {
                    mcadr_table::Piece::Text(chunk) => push_text_and_fields(&chunk, &mut spans),
                    mcadr_table::Piece::Fraction { over, under } => {
                        spans.push(TextSpan::Fraction { over, under, bar: true, style: InlineStyle::default() });
                    }
                }
            }
            lines.push(spans);
        }
        Self { lines }
    }

    /// Replaces dynamic `{key}` fields and [`TextSpan::Field`] nodes using `props`.
    pub fn resolve_fields(&self, props: &BTreeMap<String, String>) -> Self {
        let lines = self.lines.iter().map(|line| line.iter().map(|span| span.resolve_fields(props)).collect()).collect();
        Self { lines }
    }
}

fn push_text_and_fields(chunk: &str, out: &mut Vec<TextSpan>) {
    let mut rest = chunk;
    while let Some(open) = rest.find('{') {
        if open > 0 {
            out.push(TextSpan::Text { text: rest[..open].to_string(), style: InlineStyle::default() });
        }
        let after = &rest[open + 1..];
        if let Some(close) = after.find('}') {
            let key = &after[..close];
            if !key.is_empty() && !key.contains('{') {
                out.push(TextSpan::Field { key: key.to_string(), style: InlineStyle::default() });
                rest = &after[close + 1..];
                continue;
            }
        }
        out.push(TextSpan::Text { text: "{".to_string(), style: InlineStyle::default() });
        rest = after;
    }
    if !rest.is_empty() {
        out.push(TextSpan::Text { text: rest.to_string(), style: InlineStyle::default() });
    }
}

/// One entry in the shared engineering & GOST special symbol catalog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SymbolEntry {
    pub symbol: &'static str,
    pub name: &'static str,
    pub category: &'static str,
}

/// Shared catalog of GOST and engineering special symbols for text and table editors.
pub const SPECIAL_SYMBOLS: &[SymbolEntry] = &[
    SymbolEntry { symbol: "⌀", name: "Диаметр", category: "Размеры" },
    SymbolEntry { symbol: "±", name: "Плюс-минус", category: "Размеры" },
    SymbolEntry { symbol: "°", name: "Градус", category: "Размеры" },
    SymbolEntry { symbol: "′", name: "Минута", category: "Размеры" },
    SymbolEntry { symbol: "″", name: "Секунда", category: "Размеры" },
    SymbolEntry { symbol: "□", name: "Квадрат", category: "Размеры" },
    SymbolEntry { symbol: "∠", name: "Уклон", category: "Размеры" },
    SymbolEntry { symbol: "⌒", name: "Длина дуги", category: "Размеры" },
    SymbolEntry { symbol: "×", name: "Умножение", category: "Размеры" },
    SymbolEntry { symbol: "⌖", name: "Позиционный допуск", category: "Допуски формы" },
    SymbolEntry { symbol: "◎", name: "Соосность", category: "Допуски формы" },
    SymbolEntry { symbol: "∥", name: "Параллельность", category: "Допуски формы" },
    SymbolEntry { symbol: "⊥", name: "Перпендикулярность", category: "Допуски формы" },
    SymbolEntry { symbol: "↗", name: "Биение", category: "Допуски формы" },
    SymbolEntry { symbol: "⌰", name: "Полное биение", category: "Допуски формы" },
    SymbolEntry { symbol: "○", name: "Круглость", category: "Допуски формы" },
    SymbolEntry { symbol: "⌭", name: "Цилиндричность", category: "Допуски формы" },
    SymbolEntry { symbol: "⌯", name: "Симметричность", category: "Допуски формы" },
    SymbolEntry { symbol: "⌓", name: "Профиль поверхности", category: "Допуски формы" },
    SymbolEntry { symbol: "⏥", name: "Плоскостность", category: "Допуски формы" },
    SymbolEntry { symbol: "⏤", name: "Прямолинейность", category: "Допуски формы" },
    SymbolEntry { symbol: "≤", name: "Меньше или равно", category: "Математика" },
    SymbolEntry { symbol: "≥", name: "Больше или равно", category: "Математика" },
    SymbolEntry { symbol: "≈", name: "Приблизительно", category: "Математика" },
    SymbolEntry { symbol: "≠", name: "Не равно", category: "Математика" },
    SymbolEntry { symbol: "√", name: "Корень", category: "Математика" },
    SymbolEntry { symbol: "∞", name: "Бесконечность", category: "Математика" },
    SymbolEntry { symbol: "α", name: "Альфа", category: "Греческие" },
    SymbolEntry { symbol: "β", name: "Бета", category: "Греческие" },
    SymbolEntry { symbol: "γ", name: "Гамма", category: "Греческие" },
    SymbolEntry { symbol: "δ", name: "Дельта", category: "Греческие" },
    SymbolEntry { symbol: "λ", name: "Лямбда", category: "Греческие" },
    SymbolEntry { symbol: "μ", name: "Мю", category: "Греческие" },
    SymbolEntry { symbol: "π", name: "Пи", category: "Греческие" },
    SymbolEntry { symbol: "σ", name: "Сигма", category: "Греческие" },
    SymbolEntry { symbol: "φ", name: "Фи", category: "Греческие" },
    SymbolEntry { symbol: "Ω", name: "Омега", category: "Греческие" },
    SymbolEntry { symbol: "№", name: "Номер", category: "Прочие" },
    SymbolEntry { symbol: "²", name: "Квадрат (степень)", category: "Прочие" },
    SymbolEntry { symbol: "³", name: "Куб (степень)", category: "Прочие" },
];

/// Deterministic layout of [`RichText`] inside a table-local `Rect` (`y` down, `anchor` at box bottom).
#[derive(Clone, Debug, PartialEq)]
pub struct RichTextLayout {
    pub texts: Vec<PlacedText>,
    pub lines: Vec<SheetLine>,
    pub width_mm: f64,
    pub height_mm: f64,
    pub compressed: bool,
}

struct MeasuredSpan {
    style: TextStyle,
    width_mm: f64,
    height_mm: f64,
    kind: MeasuredKind,
}

enum MeasuredKind {
    Text(String),
    Fraction { over: String, under: String, bar: bool, small_h: f64, gap: f64 },
    Subscript(String, f64),
    Superscript(String, f64),
}

struct MeasuredLine {
    spans: Vec<MeasuredSpan>,
    width_mm: f64,
    height_mm: f64,
}

/// Lays out `rich` inside `cell` (table-local coordinates, `y` down), fitting horizontally by
/// compressing down to `base_style.min_width_factor` and then scaling height if needed.
pub fn layout_rich_text(
    rich: &RichText,
    cell: mcadr_table::Rect,
    base_style: &TextStyle,
    align: Align,
    thin_width_mm: f64,
    fonts: &FontStore,
) -> Result<RichTextLayout, SheetError> {
    base_style.validate()?;
    let pad = mcadr_table::PAD.min(cell.w * 0.15);
    let available_w = (cell.w - 2.0 * pad).max(0.1);

    let mut wf_scale = 1.0;
    let mut h_scale = 1.0;

    let min_wf_scale = base_style.min_width_factor.map_or(1.0, |min_wf| (min_wf / base_style.width_factor).min(1.0));
    let initial = measure_lines(rich, base_style, 1.0, 1.0, fonts)?;
    let max_initial_w = initial.iter().map(|l| l.width_mm).fold(0.0, f64::max);

    if max_initial_w > available_w {
        if min_wf_scale < 1.0 {
            let at_min = measure_lines(rich, base_style, min_wf_scale, 1.0, fonts)?;
            let min_w = at_min.iter().map(|l| l.width_mm).fold(0.0, f64::max);
            if min_w >= available_w {
                wf_scale = min_wf_scale;
            } else {
                let (mut lo, mut hi) = (min_wf_scale, 1.0);
                for _ in 0..32 {
                    let mid = (lo + hi) * 0.5;
                    let lines = measure_lines(rich, base_style, mid, 1.0, fonts)?;
                    let w = lines.iter().map(|l| l.width_mm).fold(0.0, f64::max);
                    if w <= available_w {
                        lo = mid;
                    } else {
                        hi = mid;
                    }
                }
                wf_scale = lo;
            }
        }
        let after_wf = measure_lines(rich, base_style, wf_scale, 1.0, fonts)?;
        let w_after_wf = after_wf.iter().map(|l| l.width_mm).fold(0.0, f64::max);
        if w_after_wf > available_w && w_after_wf > 0.0 {
            h_scale = available_w / w_after_wf;
        }
    }

    let measured = measure_lines(rich, base_style, wf_scale, h_scale, fonts)?;
    let compressed = wf_scale < 1.0 - 1e-9;

    let line_gap = base_style.height_mm * h_scale * 0.25;
    let total_h = if measured.is_empty() {
        0.0
    } else {
        measured.iter().map(|l| l.height_mm).sum::<f64>() + line_gap * (measured.len().saturating_sub(1) as f64)
    };
    let max_w = measured.iter().map(|l| l.width_mm).fold(0.0, f64::max);

    let mut texts = Vec::new();
    let mut lines = Vec::new();
    let mut cursor_y = cell.y + (cell.h - total_h) * 0.5;

    for mline in &measured {
        let start_x = match align {
            Align::Left => cell.x + pad,
            Align::Center => cell.x + (cell.w - mline.width_mm) * 0.5,
            Align::Right => cell.x + cell.w - pad - mline.width_mm,
        };
        let mid_y = cursor_y + mline.height_mm * 0.5;
        let mut x = start_x;

        for span in &mline.spans {
            match &span.kind {
                MeasuredKind::Text(text) => {
                    if !text.is_empty() {
                        let by_bottom = mid_y + span.style.height_mm * 0.5;
                        texts.push(PlacedText {
                            element: DrawingElement::Text,
                            text: text.clone(),
                            anchor: [x, by_bottom],
                            width_mm: span.width_mm,
                            style: span.style.clone(),
                            align,
                            compressed,
                        });
                    }
                    x += span.width_mm;
                }
                MeasuredKind::Fraction { over, under, bar, small_h, gap } => {
                    let face = fonts.resolve_style(&span.style)?;
                    let small_style = TextStyle { height_mm: *small_h, ..span.style.clone() };
                    if !over.is_empty() {
                        let ow = face.measure_width_mm(over, *small_h, span.style.width_factor);
                        let ox = x + (span.width_mm - ow) * 0.5;
                        texts.push(PlacedText {
                            element: DrawingElement::Text,
                            text: over.clone(),
                            anchor: [ox, mid_y - gap],
                            width_mm: ow,
                            style: small_style.clone(),
                            align,
                            compressed,
                        });
                    }
                    if !under.is_empty() {
                        let uw = face.measure_width_mm(under, *small_h, span.style.width_factor);
                        let ux = x + (span.width_mm - uw) * 0.5;
                        texts.push(PlacedText {
                            element: DrawingElement::Text,
                            text: under.clone(),
                            anchor: [ux, mid_y + gap + small_h],
                            width_mm: uw,
                            style: small_style,
                            align,
                            compressed,
                        });
                    }
                    if *bar && span.width_mm > 0.0 {
                        lines.push(SheetLine {
                            element: DrawingElement::Thin,
                            from: [x, mid_y],
                            to: [x + span.width_mm, mid_y],
                            stroke: StrokeKind::Thin,
                            width_mm: thin_width_mm,
                        });
                    }
                    x += span.width_mm;
                }
                MeasuredKind::Subscript(text, small_h) => {
                    if !text.is_empty() {
                        let small_style = TextStyle { height_mm: *small_h, ..span.style.clone() };
                        let by_bottom = mid_y + span.style.height_mm * 0.5 + small_h * 0.35;
                        texts.push(PlacedText {
                            element: DrawingElement::Text,
                            text: text.clone(),
                            anchor: [x, by_bottom],
                            width_mm: span.width_mm,
                            style: small_style,
                            align,
                            compressed,
                        });
                    }
                    x += span.width_mm;
                }
                MeasuredKind::Superscript(text, small_h) => {
                    if !text.is_empty() {
                        let small_style = TextStyle { height_mm: *small_h, ..span.style.clone() };
                        let by_bottom = mid_y + span.style.height_mm * 0.5 - span.style.height_mm * 0.45;
                        texts.push(PlacedText {
                            element: DrawingElement::Text,
                            text: text.clone(),
                            anchor: [x, by_bottom],
                            width_mm: span.width_mm,
                            style: small_style,
                            align,
                            compressed,
                        });
                    }
                    x += span.width_mm;
                }
            }
        }
        cursor_y += mline.height_mm + line_gap;
    }

    Ok(RichTextLayout { texts, lines, width_mm: max_w, height_mm: total_h, compressed })
}

fn measure_lines(rich: &RichText, base_style: &TextStyle, wf_scale: f64, h_scale: f64, fonts: &FontStore) -> Result<Vec<MeasuredLine>, SheetError> {
    let min_line_h = base_style.height_mm * h_scale;
    let mut out = Vec::with_capacity(rich.lines.len());
    for line in &rich.lines {
        let mut spans = Vec::with_capacity(line.len());
        let mut total_w = 0.0;
        let mut max_h = min_line_h;

        for span in line {
            let inline = match span {
                TextSpan::Text { style, .. }
                | TextSpan::Field { style, .. }
                | TextSpan::Fraction { style, .. }
                | TextSpan::Subscript { style, .. }
                | TextSpan::Superscript { style, .. } => style,
            };
            let mut style = inline.resolve(base_style);
            style.width_factor *= wf_scale;
            style.height_mm *= h_scale;
            style.validate()?;
            let face = fonts.resolve_style(&style)?;

            let measured = match span {
                TextSpan::Text { text, .. } => {
                    let w = face.measure_width_mm(text, style.height_mm, style.width_factor);
                    MeasuredSpan { height_mm: style.height_mm, width_mm: w, style, kind: MeasuredKind::Text(text.clone()) }
                }
                TextSpan::Field { key, .. } => {
                    let text = format!("{{{key}}}");
                    let w = face.measure_width_mm(&text, style.height_mm, style.width_factor);
                    MeasuredSpan { height_mm: style.height_mm, width_mm: w, style, kind: MeasuredKind::Text(text) }
                }
                TextSpan::Fraction { over, under, bar, .. } => {
                    let small_h = style.height_mm * mcadr_table::STACK;
                    let gap = small_h / 4.0;
                    let ow = face.measure_width_mm(over, small_h, style.width_factor);
                    let uw = face.measure_width_mm(under, small_h, style.width_factor);
                    let min_w = if *bar { style.height_mm } else { 0.0 };
                    let w = ow.max(uw).max(min_w);
                    let h = 2.0 * small_h + 2.0 * gap;
                    MeasuredSpan {
                        height_mm: h,
                        width_mm: w,
                        style,
                        kind: MeasuredKind::Fraction { over: over.clone(), under: under.clone(), bar: *bar, small_h, gap },
                    }
                }
                TextSpan::Subscript { text, .. } => {
                    let small_h = style.height_mm * mcadr_table::STACK;
                    let w = face.measure_width_mm(text, small_h, style.width_factor);
                    MeasuredSpan { height_mm: style.height_mm * 1.2, width_mm: w, style, kind: MeasuredKind::Subscript(text.clone(), small_h) }
                }
                TextSpan::Superscript { text, .. } => {
                    let small_h = style.height_mm * mcadr_table::STACK;
                    let w = face.measure_width_mm(text, small_h, style.width_factor);
                    MeasuredSpan { height_mm: style.height_mm * 1.2, width_mm: w, style, kind: MeasuredKind::Superscript(text.clone(), small_h) }
                }
            };
            total_w += measured.width_mm;
            max_h = max_h.max(measured.height_mm);
            spans.push(measured);
        }
        out.push(MeasuredLine { spans, width_mm: total_w, height_mm: max_h });
    }
    Ok(out)
}

/// List marker style for a paragraph in a [`TextBlock`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ParagraphListKind {
    #[default]
    Plain,
    Numbered,
    Bulleted,
}

/// A single paragraph inside a multi-paragraph [`TextBlock`] (e.g. technical requirements).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct TextParagraph {
    pub rich: RichText,
    pub list: ParagraphListKind,
    pub indent_mm: f64,
}

/// Multi-paragraph text block with column width wrapping and list numbering.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct TextBlock {
    pub paragraphs: Vec<TextParagraph>,
    pub column_width_mm: f64,
    pub align: Align,
}

/// Lays out a [`TextBlock`] top-to-bottom from `origin` (table-local coordinates, `y` down),
/// resolving fields, numbering consecutive list items, and wrapping lines within `column_width_mm`.
pub fn layout_text_block(
    block: &TextBlock,
    props: &BTreeMap<String, String>,
    origin: [f64; 2],
    base_style: &TextStyle,
    thin_width_mm: f64,
    fonts: &FontStore,
) -> Result<RichTextLayout, SheetError> {
    base_style.validate()?;
    let mut all_texts = Vec::new();
    let mut all_lines = Vec::new();
    let mut max_w: f64 = 0.0;
    let mut cursor_y = origin[1];
    let paragraph_gap = base_style.height_mm * 0.4;
    let line_gap = base_style.height_mm * 0.25;
    let mut number_counter = 0usize;

    for (idx, para) in block.paragraphs.iter().enumerate() {
        let mut resolved = para.rich.resolve_fields(props);
        if resolved.lines.is_empty() {
            resolved.lines.push(Vec::new());
        }

        match para.list {
            ParagraphListKind::Numbered => {
                number_counter += 1;
                if let Some(first_line) = resolved.lines.first_mut() {
                    first_line.insert(0, TextSpan::Text { text: format!("{number_counter} "), style: InlineStyle::default() });
                }
            }
            ParagraphListKind::Bulleted => {
                number_counter = 0;
                if let Some(first_line) = resolved.lines.first_mut() {
                    first_line.insert(0, TextSpan::Text { text: "• ".into(), style: InlineStyle::default() });
                }
            }
            ParagraphListKind::Plain => {
                number_counter = 0;
            }
        }

        let col_w = (block.column_width_mm - para.indent_mm).max(0.1);
        let pad = mcadr_table::PAD.min(col_w * 0.15);
        let wrap_w = (col_w - 2.0 * pad).max(0.1);
        let wrapped = wrap_rich_text(&resolved, base_style, wrap_w, fonts)?;

        let measured = measure_lines(&wrapped, base_style, 1.0, 1.0, fonts)?;
        let total_h = if measured.is_empty() {
            base_style.height_mm
        } else {
            measured.iter().map(|l| l.height_mm).sum::<f64>() + line_gap * (measured.len().saturating_sub(1) as f64)
        };

        let rect = mcadr_table::Rect { x: origin[0] + para.indent_mm, y: cursor_y, w: col_w, h: total_h };
        let laid = layout_rich_text(&wrapped, rect, base_style, block.align, thin_width_mm, fonts)?;
        max_w = max_w.max(para.indent_mm + laid.width_mm);
        all_texts.extend(laid.texts);
        all_lines.extend(laid.lines);

        cursor_y += total_h;
        if idx + 1 < block.paragraphs.len() {
            cursor_y += paragraph_gap;
        }
    }

    Ok(RichTextLayout { texts: all_texts, lines: all_lines, width_mm: max_w, height_mm: cursor_y - origin[1], compressed: false })
}

fn wrap_rich_text(rich: &RichText, base_style: &TextStyle, max_w: f64, fonts: &FontStore) -> Result<RichText, SheetError> {
    let mut out_lines: Vec<Vec<TextSpan>> = Vec::new();
    for line in &rich.lines {
        let mut current: Vec<TextSpan> = Vec::new();
        let mut cur_w = 0.0;
        for span in line {
            match span {
                TextSpan::Text { text, style } => {
                    let resolved_style = style.resolve(base_style);
                    let face = fonts.resolve_style(&resolved_style)?;
                    let full_w = face.measure_width_mm(text, resolved_style.height_mm, resolved_style.width_factor);
                    if cur_w + full_w <= max_w + 1e-9 {
                        current.push(span.clone());
                        cur_w += full_w;
                        continue;
                    }
                    // Split on spaces so words wrap cleanly within `max_w`.
                    let mut buf = String::new();
                    for part in text.split_inclusive(' ') {
                        let part_w = face.measure_width_mm(part, resolved_style.height_mm, resolved_style.width_factor);
                        let buf_w =
                            if buf.is_empty() { 0.0 } else { face.measure_width_mm(&buf, resolved_style.height_mm, resolved_style.width_factor) };
                        if cur_w + buf_w + part_w <= max_w + 1e-9 || (current.is_empty() && buf.is_empty()) {
                            buf.push_str(part);
                        } else {
                            let trimmed = buf.trim_end_matches(' ');
                            if !trimmed.is_empty() {
                                current.push(TextSpan::Text { text: trimmed.to_string(), style: style.clone() });
                            }
                            out_lines.push(std::mem::take(&mut current));
                            cur_w = 0.0;
                            buf = part.trim_start_matches(' ').to_string();
                        }
                    }
                    if !buf.is_empty() {
                        cur_w += face.measure_width_mm(&buf, resolved_style.height_mm, resolved_style.width_factor);
                        current.push(TextSpan::Text { text: buf, style: style.clone() });
                    }
                }
                other => {
                    let probe = RichText { lines: vec![vec![other.clone()]] };
                    let w = measure_lines(&probe, base_style, 1.0, 1.0, fonts)?.first().map_or(0.0, |l| l.width_mm);
                    if !current.is_empty() && cur_w + w > max_w + 1e-9 {
                        out_lines.push(std::mem::take(&mut current));
                        cur_w = 0.0;
                    }
                    current.push(other.clone());
                    cur_w += w;
                }
            }
        }
        out_lines.push(current);
    }
    Ok(RichText { lines: out_lines })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::path::PathBuf;

    use super::*;

    fn bundled_fonts() -> FontStore {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap().to_path_buf();
        FontStore::load_dirs(&[root.join("fonts")]).unwrap()
    }

    #[test]
    fn parses_legacy_text_with_fractions_fields_and_newlines() {
        let rich = RichText::from_legacy_text("Лист [Б-ПН-{t} | 08пс]\n№ {doc}");
        assert_eq!(rich.lines.len(), 2);
        assert_eq!(
            rich.lines[0],
            vec![
                TextSpan::Text { text: "Лист ".into(), style: InlineStyle::default() },
                TextSpan::Fraction { over: "Б-ПН-{t}".into(), under: "08пс".into(), bar: true, style: InlineStyle::default() },
            ]
        );
        assert_eq!(
            rich.lines[1],
            vec![
                TextSpan::Text { text: "№ ".into(), style: InlineStyle::default() },
                TextSpan::Field { key: "doc".into(), style: InlineStyle::default() },
            ]
        );

        let props = BTreeMap::from([("t".into(), "2,0".into()), ("doc".into(), "123".into())]);
        let resolved = rich.resolve_fields(&props);
        assert_eq!(
            resolved.lines[0][1],
            TextSpan::Fraction { over: "Б-ПН-2,0".into(), under: "08пс".into(), bar: true, style: InlineStyle::default() }
        );
        assert_eq!(resolved.lines[1][1], TextSpan::Text { text: "123".into(), style: InlineStyle::default() });
    }

    #[test]
    fn lays_out_mixed_styles_fractions_tolerances_and_scripts() {
        let fonts = bundled_fonts();
        let base = TextStyle::gost(3.5).with_min_width_factor(0.65);
        let rich = RichText {
            lines: vec![
                vec![
                    TextSpan::Text { text: "⌀20".into(), style: InlineStyle::default() },
                    TextSpan::Text { text: "H7".into(), style: InlineStyle { bold: Some(true), ..InlineStyle::default() } },
                    TextSpan::Fraction { over: "+0,021".into(), under: "0".into(), bar: false, style: InlineStyle::default() },
                    TextSpan::Superscript { text: "2".into(), style: InlineStyle::default() },
                    TextSpan::Subscript { text: "max".into(), style: InlineStyle::default() },
                ],
                vec![TextSpan::Fraction { over: "Б-ПН-2".into(), under: "08пс".into(), bar: true, style: InlineStyle::default() }],
            ],
        };
        let cell = mcadr_table::Rect { x: 0.0, y: 0.0, w: 60.0, h: 20.0 };
        let a = layout_rich_text(&rich, cell, &base, Align::Center, 0.35, &fonts).unwrap();
        let b = layout_rich_text(&rich, cell, &base, Align::Center, 0.35, &fonts).unwrap();
        assert_eq!(a, b);
        assert_eq!(a.lines.len(), 1);
        assert!(a.texts.iter().any(|t| t.text == "+0,021"));
        assert!(a.texts.iter().any(|t| t.text == "H7" && t.style.bold));
        assert!(a.texts.iter().any(|t| t.text == "2"));
        assert!(a.texts.iter().any(|t| t.text == "max"));
    }

    #[test]
    fn compresses_rich_text_that_exceeds_cell_width() {
        let fonts = bundled_fonts();
        let base = TextStyle::gost(3.5).with_min_width_factor(0.65);
        let rich = RichText::from_legacy_text("ОЧЕНЬ.ДЛИННОЕ.ОБОЗНАЧЕНИЕ.123456.789");
        let cell = mcadr_table::Rect { x: 0.0, y: 0.0, w: 30.0, h: 10.0 };
        let laid = layout_rich_text(&rich, cell, &base, Align::Left, 0.35, &fonts).unwrap();
        assert!(laid.compressed);
        assert!(laid.width_mm <= 30.0 - 2.0 * mcadr_table::PAD + 1e-9);
    }

    #[test]
    fn special_symbols_catalog_is_non_empty_and_unique() {
        assert!(SPECIAL_SYMBOLS.len() >= 30);
        let mut seen = BTreeSet::new();
        for entry in SPECIAL_SYMBOLS {
            assert!(!entry.symbol.is_empty());
            assert!(!entry.name.is_empty());
            assert!(!entry.category.is_empty());
            assert!(seen.insert(entry.symbol), "duplicate symbol {}", entry.symbol);
        }
    }

    #[test]
    fn text_block_numbers_lists_resolves_part_fields_and_wraps_to_column_width() {
        let fonts = bundled_fonts();
        let base = TextStyle::gost(3.5);
        let block = TextBlock {
            paragraphs: vec![
                TextParagraph {
                    rich: RichText::from_legacy_text("Деталь {title} изготовить с радиусами скругления не более 2 мм."),
                    list: ParagraphListKind::Numbered,
                    indent_mm: 0.0,
                },
                TextParagraph {
                    rich: RichText::from_legacy_text("Неуказанные предельные отклонения размеров ⌀20 по H14."),
                    list: ParagraphListKind::Numbered,
                    indent_mm: 0.0,
                },
                TextParagraph {
                    rich: RichText::from_legacy_text("Примечание к чертежу"), list: ParagraphListKind::Bulleted, indent_mm: 5.0
                },
            ],
            column_width_mm: 70.0,
            align: Align::Left,
        };
        let props = BTreeMap::from([("title".into(), "Кронштейн".into())]);
        let a = layout_text_block(&block, &props, [10.0, 20.0], &base, 0.35, &fonts).unwrap();
        let b = layout_text_block(&block, &props, [10.0, 20.0], &base, 0.35, &fonts).unwrap();
        assert_eq!(a, b);
        assert!(a.texts.iter().any(|t| t.text == "1 "));
        assert!(a.texts.iter().any(|t| t.text == "Кронштейн"));
        assert!(a.texts.iter().any(|t| t.text == "2 "));
        assert!(a.texts.iter().any(|t| t.text == "• "));
        assert!(a.height_mm > 15.0);
        assert!(a.width_mm <= 70.0 + 1e-9);
    }
}
