//! Dimension geometry shared by drawing preview and PDF export.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::font::{FontFace, TextStyle};
use crate::pdf::{Geometry, Stroke};
use crate::sheet::{Align, ChainTightEnd, DimensionArrow, DimensionStyle, DrawingElement, LeaderEnding, LeaderStyle, PlacedText, SheetRect};

/// Direction of measurement on the sheet.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LinearDirection {
    Horizontal,
    Vertical,
    Aligned,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum LinearMark {
    Ordinate,
    Plain,
    Square,
    Chamfer45,
}

/// A resolved dimension. Positions are in sheet millimetres and the nominal is in model millimetres.
pub struct LinearDimension {
    pub anchors: [[f64; 2]; 2],
    pub direction: LinearDirection,
    pub placement: [f64; 2],
    pub nominal_mm: f64,
    pub mark: LinearMark,
    /// Reference size of a closed chain: the number carries a `*` (GOST 2.307-2011, 4.13, 4.4а).
    pub reference: bool,
}

/// A selected sector between two straight edges, in sheet millimetres and radians.
pub struct AngularLine {
    pub center: [f64; 2],
    pub radius_mm: f64,
    pub start_rad: f64,
    pub sweep_rad: f64,
    pub extensions_from: [f64; 2],
    /// Angular ordinate series from a common zero ray (GOST 2.307-2011, 5.50, fig. 68).
    /// `start_rad` is the zero ray and `sweep_rad` runs from it to the measured ray.
    pub from_zero: bool,
    pub reference: bool,
}

/// An arc length measured in the model, with both radii expressed on the sheet.
pub struct ArcLengthLine {
    pub center: [f64; 2],
    pub radius_mm: f64,
    pub source_radius_mm: f64,
    pub start_rad: f64,
    pub sweep_rad: f64,
    pub nominal_mm: f64,
    pub concentric: bool,
}

/// How the radius line terminates on the side opposite its arrow.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RadiusStyle {
    #[default]
    Short,
    Center,
    Jogged,
}

impl RadiusStyle {
    pub fn is_short(&self) -> bool {
        *self == Self::Short
    }
}

/// Optional sphere qualifier for radius and diameter dimensions (GOST 2.307-2011, cl. 5.39).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SpherePrefix {
    #[default]
    None,
    Word,
    Symbol,
}

impl SpherePrefix {
    pub fn is_none(&self) -> bool {
        *self == Self::None
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "",
            Self::Word => "Сфера ",
            Self::Symbol => "○",
        }
    }
}

/// A radius resolved on the sheet, with an exact model nominal.
pub struct RadiusLine {
    pub center: [f64; 2],
    pub radius_mm: f64,
    pub direction: [f64; 2],
    pub placement: [f64; 2],
    pub nominal_mm: f64,
    pub line_style: RadiusStyle,
    /// Conventional sharp intersection for fillets with radius <= 1 mm (GOST 2.307-2011, fig. 47).
    pub corner: Option<[f64; 2]>,
    pub sphere: SpherePrefix,
}

/// Rectangular cross-section callout on a leader shelf (GOST 2.307-2011, cl. 5.58, fig. 79).
pub struct RectSectionLine {
    pub tip: [f64; 2],
    pub placement: [f64; 2],
    pub first_side_mm: f64,
    pub second_side_mm: f64,
}

/// Equal radii sharing a single horizontal shelf (GOST 2.307-2011, fig. 48).
pub struct SharedRadiusLine {
    pub tips: Vec<[f64; 2]>,
    pub placement: [f64; 2],
    pub nominal_mm: f64,
}

/// Variant of diameter dimensioning (GOST 2.307-2011, cl. 5.18a, 5.25, 5.38, 5.51).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DiameterStyle {
    #[default]
    Inside,
    Outside,
    Broken,
    Stepped,
    /// A leader with the number of matching holes and their diameter.
    Holes,
}

impl DiameterStyle {
    pub fn is_inside(&self) -> bool {
        *self == Self::Inside
    }
}

/// A diameter resolved on the sheet, with an exact model nominal.
pub enum DiameterLine {
    Inside { center: [f64; 2], radius_mm: f64, direction: [f64; 2], placement: [f64; 2], nominal_mm: f64 },
    Outside(LinearDimension),
    Broken { center: [f64; 2], radius_mm: f64, direction: [f64; 2], placement: [f64; 2], nominal_mm: f64 },
    Stepped { tip: [f64; 2], normal: [f64; 2], placement: [f64; 2], nominal_mm: f64 },
}

pub fn extension_overrun_mm(text_height_mm: f64) -> f64 {
    (text_height_mm / 2.0).clamp(1.0, 5.0)
}

pub fn text_gap_mm(_text_height_mm: f64) -> f64 {
    0.8
}

/// Shift the start of an extension line away from the contour by `gap_mm` if room permits.
fn extension_start(anchor: [f64; 2], target: [f64; 2], gap_mm: f64) -> [f64; 2] {
    if gap_mm <= 0.0 {
        return anchor;
    }
    let dx = target[0] - anchor[0];
    let dy = target[1] - anchor[1];
    let len = libm::hypot(dx, dy);
    if len <= gap_mm {
        return anchor;
    }
    [anchor[0] + dx / len * gap_mm, anchor[1] + dy / len * gap_mm]
}

/// End coordinates of a dimension-line tail past an outside arrowhead base.
fn outside_tail_end(base: [f64; 2], outward: [f64; 2], style: DimensionStyle) -> [f64; 2] {
    let tail = style.outside_arrow_tail();
    [base[0] + outward[0] * tail, base[1] + outward[1] * tail]
}

/// Offset from an outside arrowhead base to the text start, and total extension length.
fn outside_text_span(style: DimensionStyle, text_height_mm: f64, label_width_mm: f64) -> (f64, f64) {
    let offset = style.outside_text_offset(text_height_mm);
    let overrun = style.outside_line_overrun(text_height_mm);
    (offset, offset + label_width_mm + overrun)
}

/// Draw a dot or 45-degree tick at a tight chain junction (GOST 2.307-2011 cl. 5.22).
fn draw_tight_end(strokes: &mut Vec<Stroke<'static>>, tip: [f64; 2], along: [f64; 2], style: DimensionStyle, width_mm: f64) {
    match style.chain_tight_end {
        ChainTightEnd::Dot => {
            strokes.push(Stroke {
                element: DrawingElement::DimensionArrow,
                geometry: Geometry::Line { from: tip, to: tip },
                width_mm: style.dot_diameter(),
                dash_mm: &[],
                dash_phase_mm: 0.0,
                round_caps: true,
            });
        }
        ChainTightEnd::Tick => {
            let half = style.tick_length() * 0.5;
            let inv = std::f64::consts::FRAC_1_SQRT_2;
            let normal = [-along[1], along[0]];
            let dir = [(along[0] + normal[0]) * inv, (along[1] + normal[1]) * inv];
            let from = [tip[0] - dir[0] * half, tip[1] - dir[1] * half];
            let to = [tip[0] + dir[0] * half, tip[1] + dir[1] * half];
            strokes.push(Stroke { element: DrawingElement::DimensionArrow, ..line_stroke(from, to, width_mm) });
        }
    }
}

/// Ends of a dimension line, ordered along its canonical direction.
#[derive(Clone, Copy)]
pub enum DimensionEnd {
    Arrow,
    Dot,
    /// The adjoining dimension draws the dot at this common end.
    SharedDot,
}

pub struct DimensionLine {
    anchors: [[f64; 2]; 2],
    pub tips: [[f64; 2]; 2],
    pub along: [f64; 2],
    pub span: f64,
    nominal_mm: f64,
    mark: LinearMark,
    reference: bool,
    ordinate_origin: Option<usize>,
}

impl LinearDimension {
    pub fn line(&self) -> Option<DimensionLine> {
        let [mut a, mut b] = self.anchors;
        let mut delta = [b[0] - a[0], b[1] - a[1]];
        let reversed = match self.direction {
            LinearDirection::Horizontal => delta[0] < 0.0,
            LinearDirection::Vertical => delta[1] < 0.0,
            LinearDirection::Aligned => delta[0] < 0.0 || (delta[0] == 0.0 && delta[1] < 0.0),
        };
        if reversed {
            std::mem::swap(&mut a, &mut b);
            delta = delta.map(|v| -v);
        }
        let (along, span) = match self.direction {
            LinearDirection::Horizontal => ([1.0, 0.0], delta[0]),
            LinearDirection::Vertical => ([0.0, 1.0], delta[1]),
            LinearDirection::Aligned => {
                let length = libm::hypot(delta[0], delta[1]);
                if length == 0.0 {
                    return None;
                }
                let component = delta[0].abs().max(delta[1].abs());
                let direction = delta.map(|value| value / component);
                let norm = libm::hypot(direction[0], direction[1]);
                (direction.map(|value| value / norm), length)
            }
        };
        if span == 0.0 || !span.is_finite() {
            return None;
        }
        let normal = [-along[1], along[0]];
        let tips = if along[1] == 0.0 {
            [[a[0], self.placement[1]], [b[0], self.placement[1]]]
        } else if along[0] == 0.0 {
            [[self.placement[0], a[1]], [self.placement[0], b[1]]]
        } else {
            [a, b].map(|anchor| {
                let level = (self.placement[0] - anchor[0]) * normal[0] + (self.placement[1] - anchor[1]) * normal[1];
                std::array::from_fn(|i| anchor[i] + normal[i] * level)
            })
        };
        tips.iter().flatten().all(|value| value.is_finite()).then_some(DimensionLine {
            anchors: [a, b],
            tips,
            along,
            span,
            nominal_mm: self.nominal_mm,
            mark: self.mark,
            reference: self.reference,
            ordinate_origin: (self.mark == LinearMark::Ordinate).then_some(usize::from(reversed)),
        })
    }
}

impl DimensionLine {
    /// Use the source anchors so moving an inclined line does not change its projected midpoint.
    pub fn midpoint_projection(&self) -> f64 {
        let [a, b] = self.anchors;
        a[0].midpoint(b[0]) * self.along[0] + a[1].midpoint(b[1]) * self.along[1]
    }

    pub fn ordinate_origin(&self) -> Option<usize> {
        self.ordinate_origin
    }

    /// Read each coordinate along its extension, beyond the end of the stroke (figure 67).
    pub fn ordinate_number(&self, end: usize, value: f64, style: DimensionStyle, text_style: &TextStyle, face: &FontFace) -> DimensionNumber {
        let text = format!("{}{}", style.format_length(value), if self.reference { "*" } else { "" });
        let width = face.measure_width_mm(&text, text_style.height_mm, text_style.width_factor);
        let mut anchor = self.tips[end];
        let axis = usize::from(self.along[0] != 0.0);
        let gap = style.text_gap(text_style.height_mm);
        let side_gap = style.text_side_gap(text_style.height_mm);
        let offset = style.extension(text_style.height_mm) + gap;
        let [min, max] = face.ink_bounds_mm(&text, text_style).unwrap_or([[0.0; 2], [width, text_style.height_mm]]);
        anchor[axis] += if anchor[axis] < self.anchors[end][axis] { -offset - max[0] } else { offset - min[0] };
        anchor[1 - axis] += if axis == 1 { text_style.height_mm / 2.0 } else { -text_style.height_mm / 2.0 };
        DimensionNumber {
            rules: style.number_rules(gap, side_gap),
            label: PlacedText {
                element: DrawingElement::DimensionText,
                text,
                anchor,
                width_mm: width,
                style: TextStyle { angle_deg: if axis == 1 { 90.0 } else { 0.0 }, ..text_style.clone() },
                align: Align::Center,
                compressed: false,
            },
            middle: self.tips[end],
            along: [self.along[1], self.along[0]],
            span: width + 2.0 * side_gap,
            stagger_side: 0.0,
            shelf_side: 1.0,
            movement: NumberMovement::Direct,
            arc_mark: false,
            needs_shelf: false,
            outside_continue: None,
        }
    }

    /// Appends extension lines, the dimension line and its end marks, then prepares the number.
    pub fn layout(
        &self,
        ends: [DimensionEnd; 2],
        style: DimensionStyle,
        width_mm: f64,
        text_style: &TextStyle,
        face: &FontFace,
        strokes: &mut Vec<Stroke<'static>>,
    ) -> DimensionLayout {
        let prefix = if self.mark == LinearMark::Square { "□" } else { "" };
        self.layout_with_prefix(prefix, ends, style, width_mm, text_style, face, strokes)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn layout_with_prefix(
        &self,
        prefix: &str,
        ends: [DimensionEnd; 2],
        style: DimensionStyle,
        width_mm: f64,
        text_style: &TextStyle,
        face: &FontFace,
        strokes: &mut Vec<Stroke<'static>>,
    ) -> DimensionLayout {
        let Self { anchors, tips, along, span, nominal_mm, .. } = *self;
        let normal = [-along[1], along[0]];
        let offset = |[x, y]: [f64; 2], along_mm: f64, normal_mm: f64| {
            [x + along_mm * along[0] + normal_mm * normal[0], y + along_mm * along[1] + normal_mm * normal[1]]
        };
        let mut extension_lines = 0;
        let mut line = |from, to, element| {
            if from != to {
                strokes.push(Stroke { element, ..line_stroke(from, to, width_mm) });
            }
        };

        let overrun = style.extension(text_style.height_mm);
        for ((anchor, tip), end) in anchors.into_iter().zip(tips).zip(ends) {
            if self.ordinate_origin.is_some() && matches!(end, DimensionEnd::SharedDot) {
                continue;
            }
            let level = (tip[0] - anchor[0]) * normal[0] + (tip[1] - anchor[1]) * normal[1];
            let end = if level < 0.0 { -overrun } else { overrun };
            let end = offset(tip, 0.0, end);
            let start = extension_start(anchor, end, style.extension_gap_mm);
            line(start, end, DrawingElement::ExtensionLine);
            extension_lines += usize::from(start != end);
        }

        let length = style.arrow_length_mm;
        let outside = self.ordinate_origin.is_none() && span < style.min_inside_span_mm();
        let inset = if outside { -length } else { length };
        let signs = [1.0, -1.0];
        let bases: [_; 2] = std::array::from_fn(|i| offset(tips[i], signs[i] * inset, 0.0));
        let [from, to] = std::array::from_fn(|i| if outside || !matches!(ends[i], DimensionEnd::Arrow) { tips[i] } else { bases[i] });
        line(from, to, DrawingElement::DimensionLine);
        if outside {
            let [left, right] = bases;
            let tails = [(outside_tail_end(left, [-along[0], -along[1]], style), left), (right, outside_tail_end(right, along, style))];
            for (end, (from, to)) in ends.into_iter().zip(tails) {
                if matches!(end, DimensionEnd::Arrow) {
                    line(from, to, DrawingElement::DimensionLine);
                }
            }
        }

        let mut arrows = Vec::with_capacity(2);
        for (i, ((end, tip), base)) in ends.into_iter().zip(tips).zip(bases).enumerate() {
            match end {
                DimensionEnd::Dot => {
                    draw_tight_end(strokes, tip, along, style, width_mm);
                    continue;
                }
                DimensionEnd::SharedDot => continue,
                DimensionEnd::Arrow => {}
            }
            arrows.push(draw_arrow(strokes, tip, base, along, signs[i] * inset, style, width_mm));
        }

        if let Some(origin) = self.ordinate_origin {
            let number = self.ordinate_number(1 - origin, nominal_mm, style, text_style, face);
            return DimensionLayout { number, extension_lines, arrows };
        }
        let star = if self.reference { "*" } else { "" };
        let text = if self.mark == LinearMark::Chamfer45 {
            format!("{}{star}", chamfer_text(style, nominal_mm))
        } else {
            format!("{prefix}{}{star}", style.format_length(nominal_mm))
        };
        let label_width = face.measure_width_mm(&text, text_style.height_mm, text_style.width_factor);
        let gap = style.text_gap(text_style.height_mm);
        let side_gap = style.text_side_gap(text_style.height_mm);
        let angle_deg = libm::atan2(along[1], along[0]).to_degrees();
        let outside_continue = outside.then(|| {
            let (text_offset, total_run) = outside_text_span(style, text_style.height_mm, label_width);
            OutsideContinue {
                bases,
                tail_len: style.outside_arrow_tail(),
                text_offset,
                total_run,
                ends_arrow: [matches!(ends[0], DimensionEnd::Arrow), matches!(ends[1], DimensionEnd::Arrow)],
            }
        });
        let number = DimensionNumber {
            rules: style.number_rules(gap, side_gap),
            label: PlacedText {
                element: DrawingElement::DimensionText,
                text,
                anchor: offset(tips[0], (span - label_width) / 2.0, gap),
                width_mm: label_width,
                style: TextStyle { angle_deg, ..text_style.clone() },
                align: Align::Center,
                compressed: false,
            },
            middle: offset(tips[0], span / 2.0, 0.0),
            along,
            span,
            stagger_side: 0.0,
            shelf_side: 1.0,
            movement: NumberMovement::Slide,
            arc_mark: false,
            needs_shelf: straight_number_needs_shelf(along, style.shelf_angle_deg),
            outside_continue,
        };
        DimensionLayout { number, extension_lines, arrows }
    }
}

fn draw_arrow(
    strokes: &mut Vec<Stroke<'static>>,
    tip: [f64; 2],
    base: [f64; 2],
    along: [f64; 2],
    run: f64,
    style: DimensionStyle,
    width_mm: f64,
) -> ArrowClearance {
    let half_width = style.arrow_width_mm / 2.0;
    let [x, y] = along;
    let [bx, by] = base;
    let points = [tip, [bx - y * -half_width, by + x * -half_width], [bx - y * half_width, by + x * half_width]];
    match style.arrow {
        DimensionArrow::FilledTriangle => {
            strokes.push(Stroke {
                element: DrawingElement::DimensionArrow,
                geometry: Geometry::Triangle { points },
                width_mm,
                dash_mm: &[],
                dash_phase_mm: 0.0,
                round_caps: false,
            });
        }
        DimensionArrow::OutlineTriangle => {
            let [tip, left, right] = points;
            for (from, to) in [(tip, left), (left, right), (right, tip)] {
                strokes.push(Stroke { element: DrawingElement::DimensionArrow, ..line_stroke(from, to, width_mm) });
            }
        }
    }
    let padding = width_mm / 2.0;
    ArrowClearance(SheetClearance {
        anchor: tip,
        cos: x,
        sin: y,
        bounds: [[run.min(0.0) - padding, -half_width - padding], [run.max(0.0) + padding, half_width + padding]],
    })
}

impl AngularLine {
    pub fn bisector_rad(&self) -> f64 {
        (self.start_rad + self.sweep_rad / 2.0).rem_euclid(std::f64::consts::TAU)
    }

    pub fn layout(
        &self,
        style: DimensionStyle,
        width_mm: f64,
        text_style: &TextStyle,
        face: &FontFace,
        strokes: &mut Vec<Stroke<'static>>,
    ) -> DimensionLayout {
        if self.from_zero {
            return self.layout_from_zero(style, width_mm, text_style, face, strokes);
        }
        let Self { center, radius_mm, start_rad, sweep_rad, extensions_from, .. } = *self;
        let point = |angle, radius| circular_point(center, angle, radius);
        let angles = [start_rad, start_rad + sweep_rad];
        let overrun = style.extension(text_style.height_mm);
        let mut extension_lines = 0;
        for (angle, from) in angles.into_iter().zip(extensions_from) {
            let to = radius_mm + if from > radius_mm { -overrun } else { overrun };
            if from != to {
                let start = extension_start(point(angle, from), point(angle, to.max(0.0)), style.extension_gap_mm);
                extension_segment(strokes, start, point(angle, to.max(0.0)), width_mm);
                extension_lines += 1;
            }
        }
        let arc = DimensionArc { center, radius_mm, start_rad, sweep_rad };
        let text = format!("{}{}", angle_text(sweep_rad), if self.reference { "*" } else { "" });
        arc.layout(style, width_mm, text_style, face, strokes, CircularNumber { text, extension_lines, arc_side: None }, [true, true])
    }

    /// The `0°` mark at the start of the common arc of an angular ordinate series (figure 68).
    pub fn zero_number(&self, style: DimensionStyle, text_style: &TextStyle, face: &FontFace) -> DimensionNumber {
        self.ray_number(self.start_rad, "0°".into(), style, text_style, face)
    }

    /// The filled mark at the start of the common dimension arc (GOST 2.307-2011, 5.50, fig. 68).
    pub fn zero_mark(&self) -> [f64; 2] {
        circular_point(self.center, self.start_rad, self.radius_mm)
    }

    /// A number at the end of the radial extension at `angle`, read along it (figure 68).
    fn ray_number(&self, angle: f64, text: String, style: DimensionStyle, text_style: &TextStyle, face: &FontFace) -> DimensionNumber {
        let gap = style.text_gap(text_style.height_mm);
        let side_gap = style.text_side_gap(text_style.height_mm);
        let width = face.measure_width_mm(&text, text_style.height_mm, text_style.width_factor);
        let [min, max] = face.ink_bounds_mm(&text, text_style).unwrap_or([[0.0; 2], [width, text_style.height_mm]]);
        let (sin, cos) = libm::sincos(angle);
        // Keep the baseline in (-90°, 90°]: a leftward or downward ray is read inwards.
        let direction_deg = angle.rem_euclid(std::f64::consts::TAU).to_degrees();
        let s = if direction_deg > 90.0 && direction_deg <= 270.0 { -1.0 } else { 1.0 };
        let along = [s * cos, s * sin];
        let normal = [-along[1], along[0]];
        let tip = circular_point(self.center, angle, self.radius_mm);
        let offset = style.extension(text_style.height_mm) + gap;
        // The ink sits past the tip in the outward ray direction; when read inwards its
        // far edge meets that offset, as the linear ordinate places a number.
        let tip_out = tip[0] * cos + tip[1] * sin;
        let along_mm = if s > 0.0 { tip_out + offset - min[0] } else { -(tip_out + offset + max[0]) };
        // Centre the ink on the radial extension line through the tip.
        let normal_mm = tip[0] * normal[0] + tip[1] * normal[1] - (min[1] + max[1]) / 2.0;
        let anchor = [along_mm * along[0] + normal_mm * normal[0], along_mm * along[1] + normal_mm * normal[1]];
        let angle_deg = libm::atan2(along[1], along[0]).to_degrees();
        DimensionNumber {
            rules: style.number_rules(gap, side_gap),
            label: PlacedText {
                element: DrawingElement::DimensionText,
                text,
                anchor,
                width_mm: width,
                style: TextStyle { angle_deg, ..text_style.clone() },
                align: Align::Center,
                compressed: false,
            },
            middle: tip,
            along,
            span: (self.radius_mm * self.sweep_rad.abs()).max(width + 2.0 * side_gap),
            stagger_side: 0.0,
            shelf_side: 1.0,
            movement: NumberMovement::Direct,
            arc_mark: false,
            needs_shelf: false,
            outside_continue: None,
        }
    }

    /// A number too steep to read radially goes on a horizontal shelf above the arc,
    /// joined to it by a short leader (the 75° and 105° numbers of figure 68).
    #[allow(clippy::too_many_arguments)]
    fn shelf_number(
        &self,
        angle: f64,
        text: String,
        style: DimensionStyle,
        width_mm: f64,
        text_style: &TextStyle,
        face: &FontFace,
        strokes: &mut Vec<Stroke<'static>>,
    ) -> DimensionNumber {
        let gap = style.text_gap(text_style.height_mm);
        let side_gap = style.text_side_gap(text_style.height_mm);
        let width = face.measure_width_mm(&text, text_style.height_mm, text_style.width_factor);
        let tip = circular_point(self.center, angle, self.radius_mm);
        let (sin, _) = libm::sincos(angle);
        let up = if sin >= 0.0 { 1.0 } else { -1.0 };
        let rise = 2.0 * text_style.height_mm;
        let shelf_y = tip[1] + up * rise;
        let shelf_len = width + 2.0 * side_gap;
        let left = tip[0];
        let right = left + shelf_len;
        strokes.push(Stroke { element: DrawingElement::DimensionLine, ..line_stroke(tip, [tip[0], shelf_y], width_mm) });
        strokes.push(Stroke { element: DrawingElement::DimensionLine, ..line_stroke([left, shelf_y], [right, shelf_y], width_mm) });
        let anchor_y = if up > 0.0 { shelf_y + gap + width_mm * 0.5 } else { shelf_y - gap - width_mm * 0.5 - text_style.height_mm };
        DimensionNumber {
            rules: style.number_rules(gap, side_gap),
            label: PlacedText {
                element: DrawingElement::DimensionText,
                text,
                anchor: [left + side_gap, anchor_y],
                width_mm: width,
                style: TextStyle { angle_deg: 0.0, ..text_style.clone() },
                align: Align::Center,
                compressed: false,
            },
            middle: tip,
            along: [1.0, 0.0],
            span: shelf_len,
            stagger_side: 0.0,
            shelf_side: 1.0,
            movement: NumberMovement::Direct,
            arc_mark: false,
            needs_shelf: false,
            outside_continue: None,
        }
    }

    /// An ordinate series member: the common arc from the zero ray to the measured ray at
    /// the shared radius, one arrow at the measured ray, and its number on the extension.
    fn layout_from_zero(
        &self,
        style: DimensionStyle,
        width_mm: f64,
        text_style: &TextStyle,
        face: &FontFace,
        strokes: &mut Vec<Stroke<'static>>,
    ) -> DimensionLayout {
        let Self { center, radius_mm, start_rad, sweep_rad, extensions_from, .. } = *self;
        let point = |angle, radius| circular_point(center, angle, radius);
        let (start, sweep, extensions) = if sweep_rad >= 0.0 {
            (start_rad, sweep_rad, extensions_from)
        } else {
            (start_rad + sweep_rad, -sweep_rad, [extensions_from[1], extensions_from[0]])
        };
        let overrun = style.extension(text_style.height_mm);
        let mut extension_lines = 0;
        for (angle, from) in [start, start + sweep].into_iter().zip(extensions) {
            let to = radius_mm + if from > radius_mm { -overrun } else { overrun };
            if from != to {
                extension_segment(strokes, point(angle, from), point(angle, to.max(0.0)), width_mm);
                extension_lines += 1;
            }
        }
        let arc = DimensionArc { center, radius_mm, start_rad: start, sweep_rad: sweep };
        // One arrow at the measured ray, pointing along the counting direction. The start
        // mark is a dot with `0°`, never an arrow (figure 68).
        let arrows = if sweep_rad >= 0.0 { [false, true] } else { [true, false] };
        let mut layout =
            arc.layout(style, width_mm, text_style, face, strokes, CircularNumber { text: String::new(), extension_lines, arc_side: None }, arrows);
        let star = if self.reference { "*" } else { "" };
        let text = format!("{}{star}", angle_text(sweep.abs()));
        let measured = start_rad + sweep_rad;
        let (sin, cos) = libm::sincos(measured);
        let direction_deg = measured.rem_euclid(std::f64::consts::TAU).to_degrees();
        let s = if direction_deg > 90.0 && direction_deg <= 270.0 { -1.0 } else { 1.0 };
        let reading_deg = libm::atan2(s * sin, s * cos).to_degrees();
        // A reading angle exactly at the limit stays radial (the 60° number of figure 68);
        // only a steeper radial direction takes a shelf. The tolerance is a display
        // threshold, not a geometric predicate.
        layout.number = if reading_deg.abs() > style.shelf_angle_deg + 1e-6 {
            self.shelf_number(measured, text, style, width_mm, text_style, face, strokes)
        } else {
            self.ray_number(measured, text, style, text_style, face)
        };
        layout
    }
}

impl ArcLengthLine {
    pub fn layout(
        &self,
        style: DimensionStyle,
        width_mm: f64,
        text_style: &TextStyle,
        face: &FontFace,
        strokes: &mut Vec<Stroke<'static>>,
    ) -> DimensionLayout {
        let Self { center, radius_mm, source_radius_mm, start_rad, sweep_rad, nominal_mm, concentric } = *self;
        let point = |angle, radius| circular_point(center, angle, radius);
        let middle = start_rad + sweep_rad / 2.0;
        // Parallel extensions preserve the endpoint's distance from the bisector.
        let half = source_radius_mm / radius_mm * libm::sin(sweep_rad / 2.0);
        let parallel = sweep_rad <= std::f64::consts::PI && half < 1.0 && half > 0.0;
        let arc = if parallel {
            let half = libm::asin(half);
            DimensionArc { center, radius_mm, start_rad: middle - half, sweep_rad: half * 2.0 }
        } else {
            DimensionArc { center, radius_mm, start_rad, sweep_rad }
        };
        let overrun = style.extension(text_style.height_mm);
        let bisector = [libm::cos(middle), libm::sin(middle)];
        for (anchor, end) in [start_rad, start_rad + sweep_rad].into_iter().zip([arc.start_rad, arc.start_rad + arc.sweep_rad]) {
            let direction = if parallel { bisector } else { [libm::cos(end), libm::sin(end)] };
            let from = point(anchor, source_radius_mm);
            let to = point(end, radius_mm);
            let reach = if !parallel && radius_mm < source_radius_mm { overrun.min(radius_mm) } else { overrun };
            let distance = reach.copysign(radius_mm - source_radius_mm);
            let to = std::array::from_fn(|i| to[i] + direction[i] * distance);
            let start = extension_start(from, to, style.extension_gap_mm);
            extension_segment(strokes, start, to, width_mm);
        }
        let disambiguate = !parallel && concentric;
        if disambiguate {
            extension_segment(strokes, point(middle, radius_mm), point(middle, source_radius_mm), width_mm);
        }
        arc.layout(
            style,
            width_mm,
            text_style,
            face,
            strokes,
            CircularNumber {
                text: style.format_length(nominal_mm),
                extension_lines: 2 + usize::from(disambiguate),
                arc_side: Some((radius_mm - source_radius_mm).signum()),
            },
            [true, true],
        )
    }
}

impl RadiusLine {
    pub fn layout(
        &self,
        style: DimensionStyle,
        width_mm: f64,
        text_style: &TextStyle,
        face: &FontFace,
        strokes: &mut Vec<Stroke<'static>>,
    ) -> DimensionLayout {
        let Self { center, radius_mm, direction, placement, nominal_mm, line_style, corner, sphere } = *self;
        let gap = style.text_gap(text_style.height_mm);
        let side_gap = style.text_side_gap(text_style.height_mm);
        let arrow_length = style.arrow_length_mm;
        let text = format!("{}R{}", sphere.as_str(), style.format_length(nominal_mm));
        let label_width = face.measure_width_mm(&text, text_style.height_mm, text_style.width_factor);
        if let Some(tip) = corner {
            let delta = [placement[0] - tip[0], placement[1] - tip[1]];
            let dist = libm::hypot(delta[0], delta[1]);
            let ray = if dist > 0.0 { [delta[0] / dist, delta[1] / dist] } else { direction };
            let readable = if ray[0] < 0.0 || (ray[0] == 0.0 && ray[1] < 0.0) { -1.0 } else { 1.0 };
            let along = ray.map(|c| c * readable);
            let (text_offset, total_run) = outside_text_span(style, text_style.height_mm, label_width);
            let needs_shelf = straight_number_needs_shelf(along, style.shelf_angle_deg) || dist < arrow_length + total_run;
            let run = if needs_shelf { dist.max(arrow_length + style.outside_arrow_tail()) } else { dist.max(arrow_length + total_run) };
            let base = [tip[0] + ray[0] * arrow_length, tip[1] + ray[1] * arrow_length];
            let end = [tip[0] + ray[0] * run, tip[1] + ray[1] * run];
            line_segment(strokes, base, end, width_mm);
            let arrow = draw_arrow(strokes, tip, base, ray, arrow_length, style, width_mm);
            let normal = [-along[1], along[0]];
            let span = run - arrow_length;
            let middle = [tip[0] + ray[0] * (arrow_length + span / 2.0), tip[1] + ray[1] * (arrow_length + span / 2.0)];
            let text_margin = label_width / 2.0 + side_gap;
            let label_center = if span > 2.0 * text_margin {
                let d = dist.clamp(
                    arrow_length + text_offset + label_width / 2.0,
                    (run - side_gap - label_width / 2.0).max(arrow_length + text_offset + label_width / 2.0),
                );
                [tip[0] + ray[0] * d, tip[1] + ray[1] * d]
            } else {
                middle
            };
            let number = DimensionNumber {
                rules: style.number_rules(gap, side_gap),
                label: PlacedText {
                    element: DrawingElement::DimensionText,
                    text,
                    anchor: std::array::from_fn(|i| label_center[i] - along[i] * label_width / 2.0 + normal[i] * gap),
                    width_mm: label_width,
                    style: TextStyle { angle_deg: libm::atan2(along[1], along[0]).to_degrees(), ..text_style.clone() },
                    align: Align::Center,
                    compressed: false,
                },
                middle: if needs_shelf { end } else { middle },
                along,
                span,
                stagger_side: 0.0,
                shelf_side: if ray[0] >= 0.0 { 1.0 } else { -1.0 },
                movement: NumberMovement::Fixed,
                arc_mark: false,
                needs_shelf,
                outside_continue: None,
            };
            return DimensionLayout { number, extension_lines: 0, arrows: vec![arrow] };
        }
        let tip = std::array::from_fn(|i| center[i] + direction[i] * radius_mm);
        let delta: [f64; 2] = std::array::from_fn(|i| placement[i] - tip[i]);
        let advance = delta[0] * direction[0] + delta[1] * direction[1];
        let lateral = direction[0] * delta[1] - direction[1] * delta[0];
        let outward = line_style != RadiusStyle::Jogged && (advance >= 0.0 || radius_mm <= arrow_length + style.arrow_gap());
        let sign = if outward { 1.0 } else { -1.0 };
        let ray = direction.map(|coordinate| coordinate * sign);
        let at = |distance| std::array::from_fn(|i| tip[i] + distance * ray[i]);

        let readable = if ray[0] < 0.0 || (ray[0] == 0.0 && ray[1] < 0.0) { -1.0 } else { 1.0 };
        let along = ray.map(|coordinate| coordinate * readable);
        let needs_shelf =
            straight_number_needs_shelf(along, style.shelf_angle_deg) || (line_style == RadiusStyle::Short && lateral.abs() > text_style.height_mm);
        let (text_offset, total_run) = outside_text_span(style, text_style.height_mm, label_width);
        let needed = arrow_length
            + if needs_shelf && line_style == RadiusStyle::Short {
                style.outside_arrow_tail()
            } else if outward {
                total_run
            } else {
                label_width + 2.0 * side_gap
            };
        let desired = (advance * sign).max(needed);
        let run = match line_style {
            RadiusStyle::Short if outward => desired,
            RadiusStyle::Short => desired.min(radius_mm),
            RadiusStyle::Center if outward => desired,
            RadiusStyle::Center => radius_mm,
            RadiusStyle::Jogged => desired.min(radius_mm - text_style.height_mm),
        };
        let base = at(arrow_length);
        let end = at(run);
        if line_style == RadiusStyle::Center && outward {
            line_segment(strokes, center, tip, width_mm);
        }
        let mark = match line_style {
            RadiusStyle::Short => None,
            RadiusStyle::Center => Some(center),
            RadiusStyle::Jogged => {
                let normal = [-ray[1], ray[0]];
                let jump = text_style.height_mm.copysign(lateral * sign);
                let knee: [f64; 2] = std::array::from_fn(|i| end[i] + normal[i] * jump);
                let tail = text_style.height_mm;
                let apparent = std::array::from_fn(|i| knee[i] + ray[i] * tail);
                line_segment(strokes, end, knee, width_mm);
                line_segment(strokes, knee, apparent, width_mm);
                Some(apparent)
            }
        };
        if let Some(center_mark) = mark {
            for axis in 0..2 {
                let mut from = center_mark;
                let mut to = center_mark;
                from[axis] -= gap;
                to[axis] += gap;
                line_segment(strokes, from, to, width_mm);
            }
        }
        line_segment(strokes, base, end, width_mm);
        let arrow = draw_arrow(strokes, tip, base, ray, arrow_length, style, width_mm);

        let normal = [-along[1], along[0]];
        let span = run - arrow_length;
        let middle = at(arrow_length + span / 2.0);
        let offset = if outward { advance } else { -advance };
        let text_margin = label_width / 2.0 + side_gap;
        let min_center = arrow_length + if outward { text_offset + label_width / 2.0 } else { text_margin };
        let max_center = (run - text_margin).max(min_center);
        let label_center = if span > 2.0 * text_margin { at(offset.clamp(min_center, max_center)) } else { middle };
        let shelf_side = if lateral == 0.0 { 1.0 } else { lateral.signum() * sign * readable };
        let number = DimensionNumber {
            rules: style.number_rules(gap, side_gap),
            label: PlacedText {
                element: DrawingElement::DimensionText,
                text,
                anchor: std::array::from_fn(|i| label_center[i] - along[i] * label_width / 2.0 + normal[i] * gap),
                width_mm: label_width,
                style: TextStyle { angle_deg: libm::atan2(along[1], along[0]).to_degrees(), ..text_style.clone() },
                align: Align::Center,
                compressed: false,
            },
            middle: if line_style == RadiusStyle::Short { end } else { middle },
            along,
            span,
            stagger_side: 0.0,
            shelf_side,
            movement: NumberMovement::Fixed,
            arc_mark: false,
            needs_shelf,
            outside_continue: None,
        };
        DimensionLayout { number, extension_lines: 0, arrows: vec![arrow] }
    }
}

impl SharedRadiusLine {
    pub fn layout(
        &self,
        style: DimensionStyle,
        width_mm: f64,
        text_style: &TextStyle,
        face: &FontFace,
        strokes: &mut Vec<Stroke<'static>>,
    ) -> DimensionLayout {
        self.layout_with_leaders(style, LeaderStyle::default(), width_mm, text_style, face, strokes)
    }

    pub fn layout_with_leaders(
        &self,
        style: DimensionStyle,
        leaders: LeaderStyle,
        width_mm: f64,
        text_style: &TextStyle,
        face: &FontFace,
        strokes: &mut Vec<Stroke<'static>>,
    ) -> DimensionLayout {
        let gap = leaders.text_gap(text_style.height_mm);
        let left_over = leaders.shelf_overrun_left(text_style.height_mm);
        let right_over = leaders.shelf_overrun_right(text_style.height_mm);
        let side_gap = left_over.max(right_over);
        let arrow_length = style.arrow_length_mm;
        let text = format!("R{}", style.format_length(self.nominal_mm));
        let label_width = face.measure_width_mm(&text, text_style.height_mm, text_style.width_factor);
        let shelf_len = (left_over + label_width + right_over).max(leaders.min_shelf_length_mm);
        let y = self.placement[1];
        let left = self.placement[0] - shelf_len / 2.0;
        let right = self.placement[0] + shelf_len / 2.0;
        let all_left = self.tips.iter().all(|tip| tip[0] <= left);
        let all_right = self.tips.iter().all(|tip| tip[0] >= right);
        let mut arrows = Vec::with_capacity(self.tips.len());
        for &tip in &self.tips {
            let knee_x = if all_left {
                left
            } else if all_right {
                right
            } else if (tip[0] - left).abs() <= (tip[0] - right).abs() {
                left
            } else {
                right
            };
            let knee = [knee_x, y];
            let dx = knee[0] - tip[0];
            let dy = knee[1] - tip[1];
            let len = libm::hypot(dx, dy);
            if len > 0.0 {
                let ray = [dx / len, dy / len];
                match leaders.ending {
                    LeaderEnding::Arrow => {
                        let base = [tip[0] + ray[0] * arrow_length, tip[1] + ray[1] * arrow_length];
                        arrows.push(draw_arrow(strokes, tip, base, ray, arrow_length, style, width_mm));
                        line_segment(strokes, base, knee, width_mm);
                    }
                    LeaderEnding::Dot => {
                        strokes.push(Stroke {
                            element: DrawingElement::DimensionArrow,
                            geometry: Geometry::Line { from: tip, to: tip },
                            width_mm: leaders.dot_diameter(style.arrow_width_mm),
                            dash_mm: &[],
                            dash_phase_mm: 0.0,
                            round_caps: true,
                        });
                        line_segment(strokes, tip, knee, width_mm);
                    }
                }
            }
        }
        line_segment(strokes, [left, y], [right, y], width_mm);
        let number = DimensionNumber {
            rules: style.number_rules(gap, side_gap),
            label: PlacedText {
                element: DrawingElement::DimensionText,
                text,
                anchor: [left + left_over, y + gap],
                width_mm: label_width,
                style: TextStyle { angle_deg: 0.0, ..text_style.clone() },
                align: Align::Center,
                compressed: false,
            },
            middle: [self.placement[0], y],
            along: [1.0, 0.0],
            span: shelf_len,
            stagger_side: 0.0,
            shelf_side: 1.0,
            movement: NumberMovement::Fixed,
            arc_mark: false,
            needs_shelf: false,
            outside_continue: None,
        }
        .with_leaders(leaders);
        DimensionLayout { number, extension_lines: 0, arrows }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SlopeFormat {
    #[default]
    Ratio,
    Percent,
    PerMille,
    Taper,
}

pub struct SlopeLine {
    pub tip: [f64; 2],
    pub placement: [f64; 2],
    /// Rise/run for a slope or diameter change/length for a taper.
    pub gradient: f64,
    pub rises_right: bool,
    /// Visible surface or cone axis in sheet coordinates, ordered from left to right.
    pub baseline: Option<[[f64; 2]; 2]>,
}

impl SlopeLine {
    pub fn layout(
        &self,
        format: SlopeFormat,
        style: DimensionStyle,
        width_mm: f64,
        text_style: &TextStyle,
        face: &FontFace,
        strokes: &mut Vec<Stroke<'static>>,
    ) -> Option<DimensionLayout> {
        // The tip points towards the lower or narrower end of the profile.
        let symbol = match (format, self.rises_right) {
            (SlopeFormat::Taper, true) => '\u{e031}',
            (SlopeFormat::Taper, false) => '⌲',
            (_, true) => '\u{e030}',
            (_, false) => '⌳',
        };
        if !face.has_glyph(symbol) {
            return None;
        }
        // Slopes are dimensionless. Preserve small nonzero inclinations even at low precision.
        let slope_style = DimensionStyle { rounding_mm: None, ..style };
        let number = |value: f64| {
            let rounded = slope_style.format_length(value);
            if rounded == "0" { value.to_string().replace('.', ",") } else { rounded }
        };
        let text = match format {
            SlopeFormat::Percent => format!("{}%", number(self.gradient * 100.0)),
            SlopeFormat::PerMille => format!("{}‰", number(self.gradient * 1000.0)),
            SlopeFormat::Ratio | SlopeFormat::Taper => format!("1:{}", number(self.gradient.recip())),
        };
        let text = format!("{symbol}{text}");
        if let Some([a, b]) = self.baseline {
            let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
            let span = libm::hypot(dx, dy);
            let width = face.measure_width_mm(&text, text_style.height_mm, text_style.width_factor);
            let gap = style.text_gap(text_style.height_mm);
            let side_gap = style.text_side_gap(text_style.height_mm);
            let margin = width / 2.0 + side_gap;
            if !(span.is_finite() && dx > 0.0 && span >= 2.0 * margin) {
                return None;
            }
            let along = [dx / span, dy / span];
            let projected = (self.placement[0] - a[0]) * along[0] + (self.placement[1] - a[1]) * along[1];
            let distance = projected.clamp(margin, span - margin) - width / 2.0;
            let anchor = [a[0] + distance * along[0] - gap * along[1], a[1] + distance * along[1] + gap * along[0]];
            let number = DimensionNumber {
                rules: style.number_rules(gap, side_gap),
                label: PlacedText {
                    element: DrawingElement::DimensionText,
                    text,
                    anchor,
                    width_mm: width,
                    style: TextStyle { angle_deg: libm::atan2(dy, dx).to_degrees(), ..text_style.clone() },
                    align: Align::Center,
                    compressed: false,
                },
                middle: self.placement,
                along,
                span,
                stagger_side: 0.0,
                shelf_side: 1.0,
                movement: NumberMovement::Direct,
                arc_mark: false,
                needs_shelf: false,
                outside_continue: None,
            };
            return Some(DimensionLayout { number, extension_lines: 0, arrows: Vec::new() });
        }
        // Keep the configured leader angle even when the cursor is near the tip.
        let [dx, dy] = std::array::from_fn(|i| self.placement[i] - self.tip[i]);
        let rise = dy.abs().max(style.arrow_length_mm);
        let knee = [self.tip[0] + leader_run(rise, style.leader_angle_deg).copysign(dx), self.tip[1] + rise.copysign(dy)];
        Some(callout(self.tip, knee, text, style, width_mm, text_style, face, strokes))
    }
}

/// Omitted chamfer with a leader at the restored corner (GOST 2.307-2011, fig. 57).
pub struct ChamferCallout {
    pub tip: [f64; 2],
    pub placement: [f64; 2],
    pub leg_mm: f64,
}

impl ChamferCallout {
    pub fn layout(
        &self,
        style: DimensionStyle,
        width_mm: f64,
        text_style: &TextStyle,
        face: &FontFace,
        strokes: &mut Vec<Stroke<'static>>,
    ) -> DimensionLayout {
        callout(self.tip, self.placement, chamfer_text(style, self.leg_mm), style, width_mm, text_style, face, strokes)
    }
}

fn chamfer_text(style: DimensionStyle, leg_mm: f64) -> String {
    format!("{}×45°", style.format_length(leg_mm))
}

impl RectSectionLine {
    pub fn layout(
        &self,
        style: DimensionStyle,
        width_mm: f64,
        text_style: &TextStyle,
        face: &FontFace,
        strokes: &mut Vec<Stroke<'static>>,
    ) -> DimensionLayout {
        let text = format!("{}×{}", style.format_length(self.first_side_mm), style.format_length(self.second_side_mm));
        callout(self.tip, self.placement, text, style, width_mm, text_style, face, strokes)
    }
}

#[allow(clippy::too_many_arguments)]
fn callout(
    tip: [f64; 2],
    placement: [f64; 2],
    text: String,
    style: DimensionStyle,
    width_mm: f64,
    text_style: &TextStyle,
    face: &FontFace,
    strokes: &mut Vec<Stroke<'static>>,
) -> DimensionLayout {
    callout_with_leaders(tip, placement, text, style, LeaderStyle::default(), width_mm, text_style, face, strokes)
}

#[allow(clippy::too_many_arguments)]
fn callout_with_leaders(
    tip: [f64; 2],
    placement: [f64; 2],
    text: String,
    style: DimensionStyle,
    leaders: LeaderStyle,
    width_mm: f64,
    text_style: &TextStyle,
    face: &FontFace,
    strokes: &mut Vec<Stroke<'static>>,
) -> DimensionLayout {
    let gap = leaders.text_gap(text_style.height_mm);
    let left_over = leaders.shelf_overrun_left(text_style.height_mm);
    let right_over = leaders.shelf_overrun_right(text_style.height_mm);
    let side_gap = left_over.max(right_over);
    let arrow_length = style.arrow_length_mm;
    let label_width = face.measure_width_mm(&text, text_style.height_mm, text_style.width_factor);
    let shelf_len = (left_over + label_width + right_over).max(leaders.min_shelf_length_mm);
    let y = placement[1];
    let knee = [placement[0], y];
    let dir = if placement[0] >= tip[0] { 1.0 } else { -1.0 };
    let end = [knee[0] + dir * shelf_len, y];
    let left = knee[0].min(end[0]);
    let right = knee[0].max(end[0]);
    let dx = knee[0] - tip[0];
    let dy = knee[1] - tip[1];
    let len = libm::hypot(dx, dy);
    let mut arrows = Vec::with_capacity(1);
    if len > 0.0 {
        let ray = [dx / len, dy / len];
        match leaders.ending {
            LeaderEnding::Arrow => {
                let base = [tip[0] + ray[0] * arrow_length, tip[1] + ray[1] * arrow_length];
                arrows.push(draw_arrow(strokes, tip, base, ray, arrow_length, style, width_mm));
                line_segment(strokes, base, knee, width_mm);
            }
            LeaderEnding::Dot => {
                strokes.push(Stroke {
                    element: DrawingElement::DimensionArrow,
                    geometry: Geometry::Line { from: tip, to: tip },
                    width_mm: leaders.dot_diameter(style.arrow_width_mm),
                    dash_mm: &[],
                    dash_phase_mm: 0.0,
                    round_caps: true,
                });
                line_segment(strokes, tip, knee, width_mm);
            }
        }
    }
    line_segment(strokes, [left, y], [right, y], width_mm);
    let number = DimensionNumber {
        rules: style.number_rules(gap, side_gap),
        label: PlacedText {
            element: DrawingElement::DimensionText,
            text,
            anchor: [left + left_over, y + gap],
            width_mm: label_width,
            style: TextStyle { angle_deg: 0.0, ..text_style.clone() },
            align: Align::Center,
            compressed: false,
        },
        middle: [(left + right) * 0.5, y],
        along: [1.0, 0.0],
        span: shelf_len,
        stagger_side: 0.0,
        shelf_side: 1.0,
        movement: NumberMovement::Fixed,
        arc_mark: false,
        needs_shelf: false,
        outside_continue: None,
    }
    .with_leaders(leaders);
    DimensionLayout { number, extension_lines: 0, arrows }
}

/// Hole-group callout for a side-on cylinder (GOST 2.307-2011, fig. 61).
#[allow(clippy::too_many_arguments)]
fn layout_holes_outside(
    line: &DimensionLine,
    placement: [f64; 2],
    count: u32,
    style: DimensionStyle,
    leaders: LeaderStyle,
    width_mm: f64,
    text_style: &TextStyle,
    face: &FontFace,
    strokes: &mut Vec<Stroke<'static>>,
) -> DimensionLayout {
    let DimensionLine { anchors, tips, along, span, nominal_mm, .. } = *line;
    let normal = [-along[1], along[0]];
    let offset = |[x, y]: [f64; 2], along_mm: f64, normal_mm: f64| {
        [x + along_mm * along[0] + normal_mm * normal[0], y + along_mm * along[1] + normal_mm * normal[1]]
    };
    let emit = |strokes: &mut Vec<Stroke<'static>>, from, to, element| {
        if from != to {
            strokes.push(Stroke { element, ..line_stroke(from, to, width_mm) });
        }
    };

    let mut extension_lines = 0;
    let overrun = style.extension(text_style.height_mm);
    for (anchor, tip) in anchors.into_iter().zip(tips) {
        let level = (tip[0] - anchor[0]) * normal[0] + (tip[1] - anchor[1]) * normal[1];
        let ext_end = offset(tip, 0.0, if level < 0.0 { -overrun } else { overrun });
        let ext_start = extension_start(anchor, ext_end, style.extension_gap_mm);
        emit(strokes, ext_start, ext_end, DrawingElement::ExtensionLine);
        extension_lines += usize::from(ext_start != ext_end);
    }

    let length = style.arrow_length_mm;
    let outside = span < style.min_inside_span_mm();
    let inset = if outside { -length } else { length };
    let signs = [1.0, -1.0];
    let bases: [_; 2] = std::array::from_fn(|i| offset(tips[i], signs[i] * inset, 0.0));
    let [dim_from, dim_to] = std::array::from_fn(|i| if outside { tips[i] } else { bases[i] });
    emit(strokes, dim_from, dim_to, DrawingElement::DimensionLine);
    let tail_len = style.outside_arrow_tail();
    if outside {
        let [left, right] = bases;
        emit(strokes, outside_tail_end(left, [-along[0], -along[1]], style), left, DrawingElement::DimensionLine);
        emit(strokes, right, outside_tail_end(right, along, style), DrawingElement::DimensionLine);
    }

    let mut arrows = Vec::with_capacity(2);
    for (i, (tip, base)) in tips.into_iter().zip(bases).enumerate() {
        arrows.push(draw_arrow(strokes, tip, base, along, signs[i] * inset, style, width_mm));
    }

    let text = format!("{count} отв. ⌀{}", style.format_length(nominal_mm));
    let gap = leaders.text_gap(text_style.height_mm);
    let left_over = leaders.shelf_overrun_left(text_style.height_mm);
    let right_over = leaders.shelf_overrun_right(text_style.height_mm);
    let side_gap = left_over.max(right_over);
    let label_width = face.measure_width_mm(&text, text_style.height_mm, text_style.width_factor);
    let shelf_len = (left_over + label_width + right_over).max(leaders.min_shelf_length_mm);

    let [end_neg, end_pos] = if outside { [offset(bases[0], -tail_len, 0.0), offset(bases[1], tail_len, 0.0)] } else { tips };
    let vertical = along[1].abs() > along[0].abs();
    let (shelf_left, shelf_right, shelf_y) = if vertical {
        // Choose the end closer to the requested placement Y (defaulting upward).
        let go_pos = if (placement[1] - tips[1][1]).abs() <= (placement[1] - tips[0][1]).abs() { along[1] >= 0.0 } else { along[1] < 0.0 };
        let end = if go_pos { end_pos } else { end_neg };
        let dir_y = if go_pos { along[1].signum() } else { -along[1].signum() };
        let min_rise = text_style.height_mm + gap;
        let knee_y = if dir_y >= 0.0 { placement[1].max(end[1] + min_rise) } else { placement[1].min(end[1] - min_rise) };
        let knee = [end[0], knee_y];
        emit(strokes, end, knee, DrawingElement::DimensionLine);
        let dir_x = if placement[0] < knee[0] { -1.0 } else { 1.0 };
        let shelf_end = [knee[0] + dir_x * shelf_len, knee[1]];
        emit(strokes, knee, shelf_end, DrawingElement::DimensionLine);
        (knee[0].min(shelf_end[0]), knee[0].max(shelf_end[0]), knee[1])
    } else {
        let mid_x = (tips[0][0] + tips[1][0]) * 0.5;
        let go_right = placement[0] >= mid_x;
        let end = if go_right { end_pos } else { end_neg };
        let dim_y = end[1];
        if (placement[1] - dim_y).abs() <= text_style.height_mm {
            let dir_x = if go_right { 1.0 } else { -1.0 };
            let shelf_end = [end[0] + dir_x * shelf_len, dim_y];
            emit(strokes, end, shelf_end, DrawingElement::DimensionLine);
            (end[0].min(shelf_end[0]), end[0].max(shelf_end[0]), dim_y)
        } else {
            let knee = [end[0], placement[1]];
            emit(strokes, end, knee, DrawingElement::DimensionLine);
            let dir_x = if go_right { 1.0 } else { -1.0 };
            let shelf_end = [knee[0] + dir_x * shelf_len, knee[1]];
            emit(strokes, knee, shelf_end, DrawingElement::DimensionLine);
            (knee[0].min(shelf_end[0]), knee[0].max(shelf_end[0]), knee[1])
        }
    };

    let number = DimensionNumber {
        rules: style.number_rules(gap, side_gap),
        label: PlacedText {
            element: DrawingElement::DimensionText,
            text,
            anchor: [shelf_left + left_over, shelf_y + gap],
            width_mm: label_width,
            style: TextStyle { angle_deg: 0.0, ..text_style.clone() },
            align: Align::Center,
            compressed: false,
        },
        middle: [(shelf_left + shelf_right) * 0.5, shelf_y],
        along: [1.0, 0.0],
        span: shelf_len,
        stagger_side: 0.0,
        shelf_side: 1.0,
        movement: NumberMovement::Fixed,
        arc_mark: false,
        needs_shelf: false,
        outside_continue: None,
    }
    .with_leaders(leaders);
    DimensionLayout { number, extension_lines, arrows }
}

impl DiameterLine {
    /// A single leader identifies all identical holes in the pattern.
    pub fn layout_holes(
        &self,
        count: u32,
        style: DimensionStyle,
        width_mm: f64,
        text_style: &TextStyle,
        face: &FontFace,
        strokes: &mut Vec<Stroke<'static>>,
    ) -> DimensionLayout {
        self.layout_holes_with_leaders(count, style, LeaderStyle::default(), width_mm, text_style, face, strokes)
    }

    /// A single leader identifies all identical holes in the pattern using the template leader rules.
    /// For side-on cylinders (`Outside`, e.g. GOST 2.307-2011, fig. 61 on a section view), draw
    /// extension lines, arrows, and extend to a horizontal shelf for the callout text.
    #[allow(clippy::too_many_arguments)]
    pub fn layout_holes_with_leaders(
        &self,
        count: u32,
        style: DimensionStyle,
        leaders: LeaderStyle,
        width_mm: f64,
        text_style: &TextStyle,
        face: &FontFace,
        strokes: &mut Vec<Stroke<'static>>,
    ) -> DimensionLayout {
        if let Self::Outside(ref linear) = *self
            && let Some(line) = linear.line()
        {
            return layout_holes_outside(&line, linear.placement, count, style, leaders, width_mm, text_style, face, strokes);
        }
        let (tip, placement, nominal_mm) = match *self {
            Self::Inside { center, radius_mm, direction, placement, nominal_mm }
            | Self::Broken { center, radius_mm, direction, placement, nominal_mm } => {
                (std::array::from_fn(|i| center[i] + direction[i] * radius_mm), placement, nominal_mm)
            }
            Self::Outside(ref linear) => (linear.anchors[0], linear.placement, linear.nominal_mm),
            Self::Stepped { tip, placement, nominal_mm, .. } => (tip, placement, nominal_mm),
        };
        let text = format!("{count} отв. ⌀{}", style.format_length(nominal_mm));
        callout_with_leaders(tip, placement, text, style, leaders, width_mm, text_style, face, strokes)
    }

    pub fn layout(
        &self,
        sphere: SpherePrefix,
        style: DimensionStyle,
        width_mm: f64,
        text_style: &TextStyle,
        face: &FontFace,
        strokes: &mut Vec<Stroke<'static>>,
    ) -> DimensionLayout {
        let prefix = format!("{}⌀", sphere.as_str());
        match *self {
            Self::Outside(ref linear) => {
                if let Some(line) = linear.line() {
                    return line.layout_with_prefix(&prefix, [DimensionEnd::Arrow; 2], style, width_mm, text_style, face, strokes);
                }
                Self::Stepped { tip: linear.anchors[0], normal: [0.0, 1.0], placement: linear.placement, nominal_mm: linear.nominal_mm }
                    .layout(sphere, style, width_mm, text_style, face, strokes)
            }
            Self::Inside { center, radius_mm, direction, placement, nominal_mm } => {
                let gap = style.text_gap(text_style.height_mm);
                let side_gap = style.text_side_gap(text_style.height_mm);
                let arrow_length = style.arrow_length_mm;
                let tail_len = style.outside_arrow_tail();
                let (text_offset, total_run) = outside_text_span(
                    style,
                    text_style.height_mm,
                    face.measure_width_mm(&format!("{prefix}{}", style.format_length(nominal_mm)), text_style.height_mm, text_style.width_factor),
                );
                let text = format!("{prefix}{}", style.format_length(nominal_mm));
                let label_width = face.measure_width_mm(&text, text_style.height_mm, text_style.width_factor);
                let readable = if direction[0] < 0.0 || (direction[0] == 0.0 && direction[1] < 0.0) { -1.0 } else { 1.0 };
                let along = direction.map(|c| c * readable);
                let normal = [-along[1], along[0]];
                let tip_neg = std::array::from_fn(|i| center[i] - along[i] * radius_mm);
                let tip_pos = std::array::from_fn(|i| center[i] + along[i] * radius_mm);
                let span = 2.0 * radius_mm;
                let outside_arrows = span < style.min_inside_span_mm();
                let mut arrows = Vec::with_capacity(2);
                if outside_arrows {
                    line_segment(strokes, tip_neg, tip_pos, width_mm);
                    let base_neg = std::array::from_fn(|i| tip_neg[i] - along[i] * arrow_length);
                    let tail_neg = outside_tail_end(base_neg, [-along[0], -along[1]], style);
                    let base_pos = std::array::from_fn(|i| tip_pos[i] + along[i] * arrow_length);
                    let tail_pos = outside_tail_end(base_pos, along, style);
                    line_segment(strokes, tail_neg, base_neg, width_mm);
                    line_segment(strokes, base_pos, tail_pos, width_mm);
                    arrows.push(draw_arrow(strokes, tip_neg, base_neg, [-along[0], -along[1]], arrow_length, style, width_mm));
                    arrows.push(draw_arrow(strokes, tip_pos, base_pos, along, arrow_length, style, width_mm));
                } else {
                    let base_neg = std::array::from_fn(|i| tip_neg[i] + along[i] * arrow_length);
                    let base_pos = std::array::from_fn(|i| tip_pos[i] - along[i] * arrow_length);
                    line_segment(strokes, base_neg, base_pos, width_mm);
                    arrows.push(draw_arrow(strokes, tip_neg, base_neg, along, arrow_length, style, width_mm));
                    arrows.push(draw_arrow(strokes, tip_pos, base_pos, [-along[0], -along[1]], arrow_length, style, width_mm));
                }
                let delta = [placement[0] - center[0], placement[1] - center[1]];
                let advance = delta[0] * along[0] + delta[1] * along[1];
                let lateral = along[0] * delta[1] - along[1] * delta[0];
                let side = if advance >= 0.0 { 1.0 } else { -1.0 };
                let half_inner = radius_mm - arrow_length - side_gap;
                let fits_half = !outside_arrows && half_inner >= label_width + side_gap;
                let needs_shelf = straight_number_needs_shelf(along, style.shelf_angle_deg) || lateral.abs() > text_style.height_mm;
                let (label_center, num_middle, num_span) = if !needs_shelf && fits_half && advance.abs() < radius_mm {
                    // GOST 2.307-2011, cl. 5.25: offset number from circle center.
                    let min_off = label_width / 2.0 + side_gap;
                    let max_off = radius_mm - arrow_length - side_gap - label_width / 2.0;
                    let off = advance.abs().clamp(min_off, max_off.max(min_off)) * side;
                    let lc = std::array::from_fn(|i| center[i] + along[i] * off);
                    (lc, lc, label_width + 2.0 * side_gap)
                } else if !needs_shelf && (advance.abs() >= radius_mm || !fits_half) {
                    // GOST 2.307-2011, fig. 36-37: extend dimension line outside for the number.
                    let base_d = radius_mm + if outside_arrows { arrow_length } else { 0.0 };
                    let start_d = if outside_arrows { radius_mm + arrow_length + tail_len } else { radius_mm };
                    let needed_end = base_d
                        + if outside_arrows { total_run } else { text_offset + label_width + style.outside_line_overrun(text_style.height_mm) };
                    let end_d = advance.abs().max(needed_end);
                    if end_d > start_d {
                        let ext_from = std::array::from_fn(|i| center[i] + along[i] * side * start_d);
                        let ext_to = std::array::from_fn(|i| center[i] + along[i] * side * end_d);
                        line_segment(strokes, ext_from, ext_to, width_mm);
                    }
                    let lc_d = base_d + text_offset + label_width / 2.0;
                    let lc = std::array::from_fn(|i| {
                        center[i] + along[i] * side * lc_d.max(end_d - style.outside_line_overrun(text_style.height_mm) - label_width / 2.0)
                    });
                    (lc, lc, label_width + 2.0 * side_gap)
                } else {
                    let mid = std::array::from_fn(|i| center[i] + along[i] * advance.clamp(-radius_mm * 0.5, radius_mm * 0.5));
                    (mid, mid, span)
                };
                let number = DimensionNumber {
                    rules: style.number_rules(gap, side_gap),
                    label: PlacedText {
                        element: DrawingElement::DimensionText,
                        text,
                        anchor: std::array::from_fn(|i| label_center[i] - along[i] * label_width / 2.0 + normal[i] * gap),
                        width_mm: label_width,
                        style: TextStyle { angle_deg: libm::atan2(along[1], along[0]).to_degrees(), ..text_style.clone() },
                        align: Align::Center,
                        compressed: false,
                    },
                    middle: num_middle,
                    along,
                    span: num_span,
                    stagger_side: 0.0,
                    shelf_side: if lateral == 0.0 { 1.0 } else { lateral.signum() },
                    movement: NumberMovement::Fixed,
                    arc_mark: false,
                    needs_shelf,
                    outside_continue: None,
                };
                DimensionLayout { number, extension_lines: 0, arrows }
            }
            Self::Broken { center, radius_mm, direction, placement, nominal_mm } => {
                let gap = style.text_gap(text_style.height_mm);
                let side_gap = style.text_side_gap(text_style.height_mm);
                let arrow_length = style.arrow_length_mm;
                let tail_len = style.outside_arrow_tail();
                let text = format!("{prefix}{}", style.format_length(nominal_mm));
                let label_width = face.measure_width_mm(&text, text_style.height_mm, text_style.width_factor);
                let (text_offset, total_run) = outside_text_span(style, text_style.height_mm, label_width);
                let tip = std::array::from_fn(|i| center[i] + direction[i] * radius_mm);
                let max_past = if style.broken_past_center_mm.is_some() { radius_mm * 0.9 } else { radius_mm * 0.5 };
                let past = style.broken_past_center().min(max_past);
                let break_end = std::array::from_fn(|i| center[i] - direction[i] * past);
                let outside_arrow = radius_mm <= arrow_length + style.arrow_gap();
                let arrow = if outside_arrow {
                    let base = std::array::from_fn(|i| tip[i] + direction[i] * arrow_length);
                    let tail = outside_tail_end(base, direction, style);
                    line_segment(strokes, break_end, tail, width_mm);
                    draw_arrow(strokes, tip, base, direction, arrow_length, style, width_mm)
                } else {
                    let base = std::array::from_fn(|i| tip[i] - direction[i] * arrow_length);
                    line_segment(strokes, break_end, base, width_mm);
                    draw_arrow(strokes, tip, base, [-direction[0], -direction[1]], arrow_length, style, width_mm)
                };
                let readable = if direction[0] < 0.0 || (direction[0] == 0.0 && direction[1] < 0.0) { -1.0 } else { 1.0 };
                let along = direction.map(|c| c * readable);
                let normal = [-along[1], along[0]];
                let delta = [placement[0] - center[0], placement[1] - center[1]];
                let advance = delta[0] * direction[0] + delta[1] * direction[1];
                let lateral = along[0] * delta[1] - along[1] * delta[0];
                let (middle, span, line_len) = if advance >= radius_mm {
                    let base_d = radius_mm + if outside_arrow { arrow_length } else { 0.0 };
                    let start_d = if outside_arrow { radius_mm + arrow_length + tail_len } else { radius_mm };
                    let needed_end = base_d + total_run;
                    let end_d = advance.max(needed_end);
                    if end_d > start_d {
                        let ext_from = std::array::from_fn(|i| center[i] + direction[i] * start_d);
                        let ext_to = std::array::from_fn(|i| center[i] + direction[i] * end_d);
                        line_segment(strokes, ext_from, ext_to, width_mm);
                    }
                    let lc_d =
                        (base_d + text_offset + label_width / 2.0).max(end_d - style.outside_line_overrun(text_style.height_mm) - label_width / 2.0);
                    let lc = std::array::from_fn(|i| center[i] + direction[i] * lc_d);
                    (lc, label_width + 2.0 * side_gap, end_d - base_d)
                } else {
                    let line_len = radius_mm + past - if outside_arrow { 0.0 } else { arrow_length };
                    let mid = std::array::from_fn(|i| center[i] + direction[i] * ((radius_mm - past) * 0.5));
                    (mid, line_len, line_len)
                };
                let needs_shelf = straight_number_needs_shelf(along, style.shelf_angle_deg)
                    || lateral.abs() > text_style.height_mm
                    || line_len < label_width + 2.0 * side_gap;
                let number = DimensionNumber {
                    rules: style.number_rules(gap, side_gap),
                    label: PlacedText {
                        element: DrawingElement::DimensionText,
                        text,
                        anchor: std::array::from_fn(|i| middle[i] - along[i] * label_width / 2.0 + normal[i] * gap),
                        width_mm: label_width,
                        style: TextStyle { angle_deg: libm::atan2(along[1], along[0]).to_degrees(), ..text_style.clone() },
                        align: Align::Center,
                        compressed: false,
                    },
                    middle,
                    along,
                    span,
                    stagger_side: 0.0,
                    shelf_side: if lateral == 0.0 { 1.0 } else { lateral.signum() },
                    movement: NumberMovement::Slide,
                    arc_mark: false,
                    needs_shelf,
                    outside_continue: None,
                };
                DimensionLayout { number, extension_lines: 0, arrows: vec![arrow] }
            }
            Self::Stepped { tip, normal, placement, nominal_mm } => {
                let gap = style.text_gap(text_style.height_mm);
                let side_gap = style.text_side_gap(text_style.height_mm);
                let arrow_length = style.arrow_length_mm;
                let text = format!("{prefix}{}", style.format_length(nominal_mm));
                let label_width = face.measure_width_mm(&text, text_style.height_mm, text_style.width_factor);
                let delta = [placement[0] - tip[0], placement[1] - tip[1]];
                let advance = delta[0] * normal[0] + delta[1] * normal[1];
                let run = advance.max(arrow_length + label_width + 2.0 * side_gap);
                let base = std::array::from_fn(|i| tip[i] + normal[i] * arrow_length);
                let end = std::array::from_fn(|i| tip[i] + normal[i] * run);
                line_segment(strokes, base, end, width_mm);
                let arrow = draw_arrow(strokes, tip, base, normal, arrow_length, style, width_mm);
                let readable = if normal[0] < 0.0 || (normal[0] == 0.0 && normal[1] < 0.0) { -1.0 } else { 1.0 };
                let along = normal.map(|c| c * readable);
                let text_normal = [-along[1], along[0]];
                let span = run - arrow_length;
                let middle = std::array::from_fn(|i| tip[i] + normal[i] * (arrow_length + span / 2.0));
                let needs_shelf = straight_number_needs_shelf(along, style.shelf_angle_deg);
                let number = DimensionNumber {
                    rules: style.number_rules(gap, side_gap),
                    label: PlacedText {
                        element: DrawingElement::DimensionText,
                        text,
                        anchor: std::array::from_fn(|i| middle[i] - along[i] * label_width / 2.0 + text_normal[i] * gap),
                        width_mm: label_width,
                        style: TextStyle { angle_deg: libm::atan2(along[1], along[0]).to_degrees(), ..text_style.clone() },
                        align: Align::Center,
                        compressed: false,
                    },
                    middle,
                    along,
                    span,
                    stagger_side: 0.0,
                    shelf_side: 1.0,
                    movement: NumberMovement::Slide,
                    arc_mark: false,
                    needs_shelf,
                    outside_continue: None,
                };
                DimensionLayout { number, extension_lines: 0, arrows: vec![arrow] }
            }
        }
    }
}

fn circular_point(center: [f64; 2], angle: f64, radius: f64) -> [f64; 2] {
    let (sin, cos) = libm::sincos(angle);
    [center[0] + radius * cos, center[1] + radius * sin]
}

struct DimensionArc {
    center: [f64; 2],
    radius_mm: f64,
    start_rad: f64,
    sweep_rad: f64,
}

struct CircularNumber {
    text: String,
    extension_lines: usize,
    arc_side: Option<f64>,
}

impl DimensionArc {
    #[allow(clippy::too_many_arguments)]
    fn layout(
        self,
        style: DimensionStyle,
        width_mm: f64,
        text_style: &TextStyle,
        face: &FontFace,
        strokes: &mut Vec<Stroke<'static>>,
        number: CircularNumber,
        arrows: [bool; 2],
    ) -> DimensionLayout {
        let CircularNumber { text, extension_lines, arc_side } = number;
        let Self { center, radius_mm, start_rad, sweep_rad } = self;
        let point = |angle, radius| circular_point(center, angle, radius);
        let angles = [start_rad, start_rad + sweep_rad];
        let middle_angle = start_rad + sweep_rad / 2.0;
        let middle = point(middle_angle, radius_mm);
        let span = radius_mm * sweep_rad;
        let length = style.arrow_length_mm;
        let outside = span < style.min_inside_span_mm();
        // Trim the arc only where an arrow is drawn; the zero end of an ordinate series
        // keeps the common arc touching its `0°` mark (figure 68).
        let trims = [if arrows[0] && !outside { length / radius_mm } else { 0.0 }, if arrows[1] && !outside { length / radius_mm } else { 0.0 }];
        strokes.push(Stroke {
            element: DrawingElement::DimensionLine,
            geometry: Geometry::Arc { center, radius_mm, start_rad: start_rad + trims[0], sweep_rad: sweep_rad - trims[0] - trims[1] },
            width_mm,
            dash_mm: &[],
            dash_phase_mm: 0.0,
            round_caps: false,
        });
        let arrow_marks: [Option<ArrowClearance>; 2] = std::array::from_fn(|index| {
            if !arrows[index] {
                return None;
            }
            let trim = trims[index];
            let angle = angles[index];
            let tip = point(angle, radius_mm);
            let inward = if index == 0 { 1.0 } else { -1.0 };
            let (base, along, run) = if outside {
                let (sin, cos) = libm::sincos(angle);
                let along = [sin * inward, -cos * inward];
                let base = std::array::from_fn(|i| tip[i] + along[i] * length);
                let tail = outside_tail_end(base, along, style);
                line_segment(strokes, tip, tail, width_mm);
                (base, along, length)
            } else {
                let base = point(angle + inward * trim, radius_mm);
                let delta = (base[0] - tip[0], base[1] - tip[1]);
                let run = libm::hypot(delta.0, delta.1);
                let (sin, cos) = libm::sincos(angle + inward * trim / 2.0);
                (base, [-sin * inward, cos * inward], run)
            };
            Some(draw_arrow(strokes, tip, base, along, run, style, width_mm))
        });

        let (sin, cos) = libm::sincos(middle_angle);
        let along = if sin >= 0.0 { [sin, -cos] } else { [-sin, cos] };
        let width = face.measure_width_mm(&text, text_style.height_mm, text_style.width_factor);
        let gap = style.text_gap(text_style.height_mm);
        let side_gap = style.text_side_gap(text_style.height_mm);
        let angle_deg = libm::atan2(along[1], along[0]).to_degrees();
        let number = DimensionNumber {
            rules: style.number_rules(gap, side_gap),
            label: PlacedText {
                element: DrawingElement::DimensionText,
                text,
                anchor: [middle[0] - along[0] * width / 2.0 - along[1] * gap, middle[1] - along[1] * width / 2.0 + along[0] * gap],
                width_mm: width,
                style: TextStyle { angle_deg, ..text_style.clone() },
                align: Align::Center,
                compressed: false,
            },
            middle,
            along,
            span,
            stagger_side: 0.0,
            shelf_side: arc_side.map_or(1.0, |side| if sin >= 0.0 { side } else { -side }),
            movement: if arc_side.is_some() { NumberMovement::Fixed } else { NumberMovement::Angular { center, radius_mm } },
            arc_mark: arc_side.is_some(),
            needs_shelf: angle_deg.abs() >= style.shelf_angle_deg,
            outside_continue: None,
        };
        DimensionLayout { number, extension_lines, arrows: arrow_marks.into_iter().flatten().collect() }
    }
}

fn angle_text(sweep_rad: f64) -> String {
    let total = (sweep_rad.to_degrees() * 3600.0).round() as u32;
    let (degrees, minutes, seconds) = (total / 3600, total / 60 % 60, total % 60);
    if seconds != 0 {
        format!("{degrees}°{minutes}'{seconds}\"")
    } else if minutes != 0 {
        format!("{degrees}°{minutes}'")
    } else {
        format!("{degrees}°")
    }
}

#[cfg(test)]
#[test]
fn angular_numbers_round_to_seconds_and_carry_units() {
    let radians = |d: f64, m: f64, s: f64| (d + m / 60.0 + s / 3600.0).to_radians();
    assert_eq!(angle_text(radians(12.0, 45.0, 30.0)), "12°45'30\"");
    assert_eq!(angle_text(radians(0.0, 17.0, 59.8)), "0°18'");
    assert_eq!(angle_text(radians(89.0, 59.0, 59.8)), "90°");
}

pub struct DimensionLayout {
    pub number: DimensionNumber,
    /// Number of extension strokes at the start of the strokes appended by the layout.
    pub extension_lines: usize,
    pub arrows: Vec<ArrowClearance>,
}

#[derive(Clone, Copy, PartialEq)]
enum NumberMovement {
    Slide,
    Angular {
        center: [f64; 2],
        radius_mm: f64,
    },
    Fixed,
    /// Explicitly placed at the surface or axis, without a fallback leader.
    Direct,
}

struct OutsideContinue {
    bases: [[f64; 2]; 2],
    tail_len: f64,
    text_offset: f64,
    total_run: f64,
    ends_arrow: [bool; 2],
}

struct NumberRules {
    gap: f64,
    side_gap: f64,
    shelf_angle_deg: f64,
    leader_angle_deg: f64,
    leaders: LeaderStyle,
}

impl DimensionStyle {
    fn number_rules(self, gap: f64, side_gap: f64) -> NumberRules {
        NumberRules { gap, side_gap, shelf_angle_deg: self.shelf_angle_deg, leader_angle_deg: self.leader_angle_deg, leaders: LeaderStyle::default() }
    }
}

/// A number ready to place once all non-breakable drawing strokes are known.
pub struct DimensionNumber {
    rules: NumberRules,
    label: PlacedText,
    middle: [f64; 2],
    along: [f64; 2],
    span: f64,
    stagger_side: f64,
    shelf_side: f64,
    movement: NumberMovement,
    arc_mark: bool,
    needs_shelf: bool,
    outside_continue: Option<OutsideContinue>,
}

impl DimensionNumber {
    pub fn set_stagger(&mut self, side: f64) {
        self.stagger_side = side;
    }

    pub fn with_leaders(mut self, leaders: LeaderStyle) -> Self {
        self.rules.leaders = leaders;
        self
    }

    /// Keep the dimension line fixed. Move just the number, adding a shelf when needed.
    #[allow(clippy::too_many_arguments)]
    pub fn place(
        self,
        face: &FontFace,
        width_mm: f64,
        frame: SheetRect,
        solid: &[Stroke<'_>],
        forbidden_rects: &[SheetRect],
        own_strokes: std::ops::Range<usize>,
        annotations: &mut Vec<Stroke<'static>>,
        masks: &mut Vec<SheetClearance>,
    ) -> Option<PlacedText> {
        let Self { rules, mut label, middle, along, span, stagger_side, shelf_side, movement, arc_mark, needs_shelf, outside_continue } = self;
        let gap = rules.gap;
        let side_gap = rules.side_gap;
        let mut mask = SheetClearance::for_text_padded(&label, face, side_gap / 2.0, gap / 2.0)?;
        let ink_y_min = face.ink_bounds_mm(&label.text, &label.style).map_or(0.0, |[min, _]| min[1]);
        let arc = arc_mark.then(|| {
            let half_sweep = std::f64::consts::FRAC_PI_6;
            let radius_mm = label.width_mm.min(label.style.height_mm);
            let peak = mask.bounds[1][1] + radius_mm * (1.0 - libm::cos(half_sweep));
            mask.bounds[1][1] = peak + gap / 2.0 + width_mm / 2.0;
            (label.width_mm / 2.0, peak - radius_mm, half_sweep, radius_mm)
        });
        let draw_mark = |mask: &SheetClearance, annotations: &mut Vec<Stroke<'static>>| {
            if let Some((x, y, half_sweep, radius_mm)) = arc {
                annotations.push(Stroke {
                    element: DrawingElement::DimensionText,
                    geometry: Geometry::Arc {
                        center: [mask.anchor[0] + x * mask.cos - y * mask.sin, mask.anchor[1] + x * mask.sin + y * mask.cos],
                        radius_mm,
                        start_rad: std::f64::consts::FRAC_PI_2 - half_sweep + libm::atan2(mask.sin, mask.cos),
                        sweep_rad: 2.0 * half_sweep,
                    },
                    width_mm,
                    dash_mm: &[],
                    dash_phase_mm: 0.0,
                    round_caps: false,
                });
            }
        };
        let normal = [-along[1], along[0]];
        let baseline_gap = (gap + width_mm / 2.0).max(-ink_y_min + width_mm / 2.0 + 0.05);
        mask.bounds[0][1] = ink_y_min.max(-(baseline_gap - width_mm / 2.0) + 1e-4);
        if movement != NumberMovement::Direct {
            for (coordinate, normal) in label.anchor.iter_mut().zip(normal) {
                *coordinate += normal * (baseline_gap - gap);
            }
        }
        let mut spans = Vec::new();
        let forbidden_masks: Vec<_> = forbidden_rects.iter().copied().map(SheetClearance::from_rect).collect();
        let clear = |mask: &SheetClearance, annotations: &[Stroke<'_>], spans: &mut Vec<[f64; 2]>| {
            mask.inside(frame)
                && !forbidden_masks.iter().any(|rect| mask.overlaps(rect))
                && !masks.iter().any(|other| mask.overlaps(other))
                && !solid.iter().chain(annotations).any(|stroke| mask.crosses(stroke, spans))
        };
        let diameter = libm::hypot(frame.w, frame.h);
        // Bound the number of candidates even for profiles with very small lettering.
        let step = gap.max(diameter / 512.0);
        let room = (span - (label.width_mm + 2.0 * side_gap)) / 2.0;
        if room >= 0.0 && !needs_shelf {
            let limit = if movement == NumberMovement::Slide { room.min(diameter) } else { 0.0 };
            let preferred = (label.width_mm / 2.0 + side_gap).min(room.min(diameter)) * stagger_side;
            let stagger = (preferred != 0.0).then_some(preferred);
            for offset in stagger.into_iter().chain(offsets(limit, step)) {
                let mut candidate = mask;
                let mut angle_deg = label.style.angle_deg;
                if let NumberMovement::Angular { center, radius_mm } = movement
                    && offset != 0.0
                {
                    // Rotate the baseline and its clearance together about the vertex.
                    let delta = offset / radius_mm;
                    angle_deg += delta.to_degrees();
                    if angle_deg.abs() >= rules.shelf_angle_deg {
                        continue;
                    }
                    let (sin, cos) = libm::sincos(delta);
                    let x = label.anchor[0] - center[0];
                    let y = label.anchor[1] - center[1];
                    candidate.anchor = [center[0] + x * cos - y * sin, center[1] + x * sin + y * cos];
                    (candidate.sin, candidate.cos) = libm::sincos(angle_deg.to_radians());
                } else {
                    candidate.anchor = std::array::from_fn(|i| label.anchor[i] + along[i] * offset);
                }
                if clear(&candidate, annotations, &mut spans) {
                    draw_mark(&candidate, annotations);
                    masks.push(candidate);
                    label.anchor = candidate.anchor;
                    label.style.angle_deg = angle_deg;
                    return Some(label);
                }
            }
        }

        if movement == NumberMovement::Direct {
            return None;
        }
        // Try extending the dimension line past an outside arrow before falling back to a shelf.
        if !needs_shelf && let Some(cont) = outside_continue {
            for side in [1usize, 0usize] {
                if !cont.ends_arrow[side] {
                    continue;
                }
                let sign = if side == 1 { 1.0 } else { -1.0 };
                let base = cont.bases[side];
                let start_d = cont.tail_len;
                let end_d = cont.total_run;
                let ext_from = std::array::from_fn(|i| base[i] + along[i] * sign * start_d);
                let ext_to = std::array::from_fn(|i| base[i] + along[i] * sign * end_d);
                let ext_stroke = line_stroke(ext_from, ext_to, width_mm);
                let text_start = if side == 1 { cont.text_offset } else { -(cont.text_offset + label.width_mm) };
                let anchor = std::array::from_fn(|i| base[i] + along[i] * text_start + normal[i] * baseline_gap);
                let candidate = SheetClearance { anchor, ..mask };
                if (end_d <= start_d
                    || (stroke_inside_rect(ext_stroke, frame) && !forbidden_rects.iter().any(|&rect| stroke_intersects_rect(ext_stroke, rect))))
                    && clear(&candidate, annotations, &mut spans)
                    && (end_d <= start_d || !masks.iter().any(|other| other.crosses(&ext_stroke, &mut spans)))
                {
                    if end_d > start_d {
                        annotations.push(ext_stroke);
                    }
                    draw_mark(&candidate, annotations);
                    masks.push(candidate);
                    label.anchor = anchor;
                    return Some(label);
                }
            }
        }
        label.style.angle_deg = 0.0;
        let rise = label.style.height_mm;
        let max_offset = if movement == NumberMovement::Slide { (span / 2.0).min(diameter) } else { 0.0 };
        let leader_gap = rules.leaders.text_gap(label.style.height_mm);
        let leader_baseline_gap = (leader_gap + width_mm / 2.0).max(-ink_y_min + width_mm / 2.0 + 0.05);
        let mut shelf_mask = SheetClearance { sin: 0.0, cos: 1.0, ..mask };
        shelf_mask.bounds[0][1] = ink_y_min.max(-(leader_baseline_gap - width_mm / 2.0) + 1e-4);
        let left_over = rules.leaders.shelf_overrun_left(label.style.height_mm);
        let right_over = rules.leaders.shelf_overrun_right(label.style.height_mm);
        let shelf_length = (left_over + label.width_mm + right_over).max(rules.leaders.min_shelf_length_mm);
        let tangent = (span / 4.0).min(side_gap);
        for avoid_crossing in [true, false] {
            for level in [1.0, 2.0, 3.0, -1.0, -2.0, -3.0] {
                let side = (shelf_side * level).signum();
                let normal_offset = rise * side;
                let [dx, dy]: [f64; 2] = std::array::from_fn(|i| normal[i] * normal_offset + along[i] * tangent);
                // Apply the sheet angle while preserving the leader direction.
                let vertical = if dy == 0.0 { side } else { dy.signum() };
                let horizontal = dx.signum();
                let height = rise * f64::abs(level) + if vertical < 0.0 { leader_baseline_gap } else { 0.0 };
                let run = leader_run(height, rules.leader_angle_deg);
                for offset in offsets(max_offset, step) {
                    let from: [f64; 2] = std::array::from_fn(|i| middle[i] + along[i] * offset);
                    let knee = [from[0] + horizontal * run, from[1] + vertical * height];
                    for direction in [horizontal, -horizontal] {
                        let end = [knee[0] + direction * shelf_length, knee[1]];
                        let anchor = [knee[0].min(end[0]) + left_over, knee[1] + leader_baseline_gap];
                        let candidate = SheetClearance { anchor, ..shelf_mask };
                        let shelf = [line_stroke(from, knee, width_mm), line_stroke(knee, end, width_mm)];
                        if clear(&candidate, annotations, &mut spans)
                            && shelf.iter().all(|stroke| {
                                stroke_inside_rect(*stroke, frame)
                                    && !candidate.crosses(stroke, &mut spans)
                                    && !masks.iter().any(|mask| mask.crosses(stroke, &mut spans))
                                    && !forbidden_rects.iter().any(|&rect| stroke_intersects_rect(*stroke, rect))
                            })
                            && (!avoid_crossing
                                || shelf.iter().all(|stroke| {
                                    let Geometry::Line { from: a, to: b } = stroke.geometry else { return true };
                                    !solid.iter().any(|other| {
                                        let Geometry::Line { from: c, to: d } = other.geometry else { return false };
                                        segments_cross_interior(a, b, c, d)
                                    }) && !annotations.iter().enumerate().any(|(idx, other)| {
                                        if own_strokes.contains(&idx) {
                                            return false;
                                        }
                                        let Geometry::Line { from: c, to: d } = other.geometry else { return false };
                                        segments_cross_interior(a, b, c, d)
                                    })
                                }))
                        {
                            annotations.extend(shelf);
                            draw_mark(&candidate, annotations);
                            masks.push(candidate);
                            label.anchor = anchor;
                            return Some(label);
                        }
                    }
                }
            }
        }
        None
    }
}

// GOST 2.307-2011, figures 32 and 33. The reading direction points right or straight up.
fn straight_number_needs_shelf([x, y]: [f64; 2], angle_deg: f64) -> bool {
    // Preserve the exact slope comparison at the standard 60° boundary.
    let slope = if angle_deg == 60.0 { libm::sqrt(3.0) } else { libm::tan(angle_deg.to_radians()) };
    y < 0.0 && -y >= x * slope
}

fn leader_run(rise: f64, angle_deg: f64) -> f64 {
    if angle_deg == 45.0 { rise } else { rise / libm::tan(angle_deg.to_radians()) }
}

fn offsets(limit: f64, step: f64) -> impl Iterator<Item = f64> {
    std::iter::once(0.0).chain((1..=(limit / step).ceil() as usize).flat_map(move |i| {
        let offset = (i as f64 * step).min(limit);
        [offset, -offset]
    }))
}

pub fn text_clearances(texts: &[PlacedText], face: &FontFace) -> Vec<SheetClearance> {
    texts.iter().filter_map(|text| SheetClearance::for_text(text, face, text_gap_mm(text.style.height_mm))).collect()
}

fn segments_cross_interior(a: [f64; 2], b: [f64; 2], c: [f64; 2], d: [f64; 2]) -> bool {
    let cross = |u: [f64; 2], v: [f64; 2], w: [f64; 2]| (v[0] - u[0]) * (w[1] - u[1]) - (v[1] - u[1]) * (w[0] - u[0]);
    cross(a, b, c) * cross(a, b, d) < 0.0 && cross(c, d, a) * cross(c, d, b) < 0.0
}

fn segment_intersects_rect(from: [f64; 2], to: [f64; 2], rect: SheetRect) -> bool {
    let mut t0 = 0.0_f64;
    let mut t1 = 1.0_f64;
    let d = [to[0] - from[0], to[1] - from[1]];
    let bounds = [[rect.x, rect.x + rect.w], [rect.y, rect.y + rect.h]];
    for i in 0..2 {
        let [lo, hi] = bounds[i];
        if d[i] == 0.0 {
            if from[i] < lo || from[i] > hi {
                return false;
            }
        } else {
            let inv = 1.0 / d[i];
            let (mut s0, mut s1) = ((lo - from[i]) * inv, (hi - from[i]) * inv);
            if s0 > s1 {
                std::mem::swap(&mut s0, &mut s1);
            }
            t0 = t0.max(s0);
            t1 = t1.min(s1);
            if t0 > t1 {
                return false;
            }
        }
    }
    true
}

fn point_in_triangle(p: [f64; 2], [a, b, c]: [[f64; 2]; 3]) -> bool {
    let cross = |u: [f64; 2], v: [f64; 2], w: [f64; 2]| (v[0] - u[0]) * (w[1] - u[1]) - (v[1] - u[1]) * (w[0] - u[0]);
    let d1 = cross(a, b, p);
    let d2 = cross(b, c, p);
    let d3 = cross(c, a, p);
    !(d1 < 0.0 || d2 < 0.0 || d3 < 0.0) || !(d1 > 0.0 || d2 > 0.0 || d3 > 0.0)
}

pub fn stroke_inside_rect(stroke: Stroke<'_>, rect: SheetRect) -> bool {
    let point_inside = |p: [f64; 2]| p[0] >= rect.x && p[0] <= rect.x + rect.w && p[1] >= rect.y && p[1] <= rect.y + rect.h;
    match stroke.geometry {
        Geometry::Line { from, to } => point_inside(from) && point_inside(to),
        Geometry::Triangle { points } => points.into_iter().all(point_inside),
        Geometry::Arc { center, radius_mm, start_rad, sweep_rad } => {
            use std::f64::consts::{FRAC_PI_2, PI, TAU};
            if !point_inside(circular_point(center, start_rad, radius_mm)) || !point_inside(circular_point(center, start_rad + sweep_rad, radius_mm))
            {
                return false;
            }
            if sweep_rad == 0.0 {
                return true;
            }
            for cardinal in [0.0, FRAC_PI_2, PI, 3.0 * FRAC_PI_2] {
                let frac = ((cardinal - start_rad) * sweep_rad.signum()).rem_euclid(TAU) / sweep_rad.abs();
                if frac > 0.0 && frac < 1.0 && !point_inside(circular_point(center, cardinal, radius_mm)) {
                    return false;
                }
            }
            true
        }
    }
}

pub fn stroke_intersects_rect(stroke: Stroke<'_>, rect: SheetRect) -> bool {
    match stroke.geometry {
        Geometry::Line { from, to } => segment_intersects_rect(from, to, rect),
        Geometry::Triangle { points } => {
            let [a, b, c] = points;
            [(a, b), (b, c), (c, a)].into_iter().any(|(u, v)| segment_intersects_rect(u, v, rect))
                || [[rect.x, rect.y], [rect.x + rect.w, rect.y], [rect.x + rect.w, rect.y + rect.h], [rect.x, rect.y + rect.h]]
                    .into_iter()
                    .any(|corner| point_in_triangle(corner, points))
        }
        Geometry::Arc { center, radius_mm, start_rad, sweep_rad } => {
            let steps = 16usize;
            let mut prev = circular_point(center, start_rad, radius_mm);
            for i in 1..=steps {
                let next = circular_point(center, start_rad + sweep_rad * (i as f64 / steps as f64), radius_mm);
                if segment_intersects_rect(prev, next, rect) {
                    return true;
                }
                prev = next;
            }
            false
        }
    }
}

fn extension_segment(strokes: &mut Vec<Stroke<'static>>, from: [f64; 2], to: [f64; 2], width_mm: f64) {
    strokes.push(Stroke { element: DrawingElement::ExtensionLine, ..line_stroke(from, to, width_mm) });
}

fn line_segment(strokes: &mut Vec<Stroke<'static>>, from: [f64; 2], to: [f64; 2], width_mm: f64) {
    strokes.push(line_stroke(from, to, width_mm));
}

fn line_stroke(from: [f64; 2], to: [f64; 2], width_mm: f64) -> Stroke<'static> {
    Stroke {
        element: DrawingElement::DimensionLine,
        geometry: Geometry::Line { from, to },
        width_mm,
        dash_mm: &[],
        dash_phase_mm: 0.0,
        round_caps: false,
    }
}

/// A rectangular clearance in local coordinates.
#[derive(Clone, Copy)]
pub struct SheetClearance {
    anchor: [f64; 2],
    sin: f64,
    cos: f64,
    bounds: [[f64; 2]; 2],
}

impl SheetClearance {
    fn from_rect(rect: SheetRect) -> Self {
        Self { anchor: [rect.x, rect.y], sin: 0.0, cos: 1.0, bounds: [[0.0, 0.0], [rect.w, rect.h]] }
    }

    fn for_text(label: &PlacedText, face: &FontFace, gap: f64) -> Option<Self> {
        let padding = gap / 2.0;
        Self::for_text_padded(label, face, padding, padding)
    }

    fn for_text_padded(label: &PlacedText, face: &FontFace, pad_x: f64, pad_y: f64) -> Option<Self> {
        let [min, max] = face.ink_bounds_mm(&label.text, &label.style)?;
        let (sin, cos) = libm::sincos(label.style.angle_deg.to_radians());
        Some(Self { anchor: label.anchor, sin, cos, bounds: [[min[0] - pad_x, min[1] - pad_y], [max[0] + pad_x, max[1] + pad_y]] })
    }

    fn local(&self, [x, y]: [f64; 2]) -> [f64; 2] {
        let [x, y] = [x - self.anchor[0], y - self.anchor[1]];
        [x * self.cos + y * self.sin, y * self.cos - x * self.sin]
    }

    fn corners(&self) -> [[f64; 2]; 4] {
        let [[left, bottom], [right, top]] = self.bounds;
        [[left, bottom], [right, bottom], [right, top], [left, top]]
            .map(|[x, y]| [self.anchor[0] + x * self.cos - y * self.sin, self.anchor[1] + x * self.sin + y * self.cos])
    }

    fn inside(&self, frame: SheetRect) -> bool {
        self.corners().into_iter().all(|[x, y]| x >= frame.x && x <= frame.x + frame.w && y >= frame.y && y <= frame.y + frame.h)
    }

    fn separated(&self, points: &[[f64; 2]]) -> bool {
        let [[left, bottom], [right, top]] = self.bounds;
        let points = points.iter().map(|&p| self.local(p));
        let (mut min, mut max) = ([f64::INFINITY; 2], [f64::NEG_INFINITY; 2]);
        for p in points {
            for axis in 0..2 {
                min[axis] = min[axis].min(p[axis]);
                max[axis] = max[axis].max(p[axis]);
            }
        }
        max[0] < left || min[0] > right || max[1] < bottom || min[1] > top
    }

    fn overlaps(&self, other: &Self) -> bool {
        !self.separated(&other.corners()) && !other.separated(&self.corners())
    }

    fn crosses(&self, stroke: &Stroke<'_>, spans: &mut Vec<[f64; 2]>) -> bool {
        if let Geometry::Triangle { points } = stroke.geometry {
            // Conservatively reserve the arrow's projection onto the two mask axes.
            return !self.separated(&points);
        }
        spans.clear();
        self.hidden_spans(stroke.geometry, stroke.width_mm, spans);
        !spans.is_empty()
    }

    fn hidden_spans(&self, geometry: Geometry, width: f64, spans: &mut Vec<[f64; 2]>) {
        let [min, max] = self.bounds;
        let min = min.map(|x| x - width / 2.0);
        let max = max.map(|x| x + width / 2.0);
        match geometry {
            Geometry::Line { from, to } => {
                let a = self.local(from);
                let b = self.local(to);
                let (mut lo, mut hi) = (0.0_f64, 1.0_f64);
                for axis in 0..2 {
                    let d = b[axis] - a[axis];
                    if d == 0.0 {
                        if a[axis] < min[axis] || a[axis] > max[axis] {
                            return;
                        }
                    } else {
                        let u = (min[axis] - a[axis]) / d;
                        let v = (max[axis] - a[axis]) / d;
                        lo = lo.max(u.min(v));
                        hi = hi.min(u.max(v));
                    }
                }
                if lo < hi {
                    spans.push([lo, hi]);
                }
            }
            Geometry::Arc { center, radius_mm, start_rad, sweep_rad } => {
                use std::f64::consts::{FRAC_PI_2, TAU};
                let center = self.local(center);
                if (0..2).any(|axis| center[axis] + radius_mm < min[axis] || center[axis] - radius_mm > max[axis]) {
                    return;
                }
                let start = start_rad - libm::atan2(self.sin, self.cos);
                let mut breaks = [0.0_f64; 10];
                breaks[1] = 1.0;
                let mut count = 2;
                for axis in 0..2 {
                    for edge in [min[axis], max[axis]] {
                        let v = (edge - center[axis]) / radius_mm;
                        if v.abs() <= 1.0 {
                            let angle = libm::acos(v);
                            for root in [-angle, angle] {
                                let crossing = root + (axis as f64) * FRAC_PI_2;
                                let fraction = ((crossing - start) * sweep_rad.signum()).rem_euclid(TAU) / sweep_rad.abs();
                                if 0.0 < fraction && fraction < 1.0 {
                                    breaks[count] = fraction;
                                    count += 1;
                                }
                            }
                        }
                    }
                }
                let breaks = &mut breaks[..count];
                breaks.sort_unstable_by(f64::total_cmp);
                for pair in breaks.windows(2) {
                    let [a, b] = [pair[0], pair[1]];
                    let angle = start + (a + b) / 2.0 * sweep_rad;
                    let (sin, cos) = libm::sincos(angle);
                    let point = [center[0] + radius_mm * cos, center[1] + radius_mm * sin];
                    if a < b && (0..2).all(|axis| min[axis] <= point[axis] && point[axis] <= max[axis]) {
                        spans.push([a, b]);
                    }
                }
            }
            Geometry::Triangle { .. } => {}
        }
    }
}

/// Clearance reserved for an arrow near an obstructing contour or extension line.
#[derive(Clone, Copy)]
pub struct ArrowClearance(SheetClearance);

pub fn break_around_arrows<'a>(stroke: Stroke<'a>, arrows: &[ArrowClearance], hidden: &mut Vec<[f64; 2]>, emit: impl FnMut(Stroke<'a>)) {
    hidden.clear();
    for &ArrowClearance(clearance) in arrows {
        let start = hidden.len();
        clearance.hidden_spans(stroke.geometry, stroke.width_mm, hidden);
        if hidden.len() == start {
            continue;
        }
        // Preserve ink at the tip: this is the line the arrow rests on.
        let end = hidden.len();
        SheetClearance { bounds: [[0.0; 2]; 2], ..clearance }.hidden_spans(stroke.geometry, stroke.width_mm, hidden);
        hidden.truncate(if hidden.len() == end { end } else { start });
    }
    emit_fragments(stroke, hidden, emit);
}

/// Emits the visible fragments of a centre line and keeps the dash phase through its gaps.
pub fn break_centerline<'a>(stroke: Stroke<'a>, labels: &[SheetClearance], hidden: &mut Vec<[f64; 2]>, emit: impl FnMut(Stroke<'a>)) {
    hidden.clear();
    for label in labels {
        label.hidden_spans(stroke.geometry, stroke.width_mm, hidden);
    }
    emit_fragments(stroke, hidden, emit);
}

fn emit_fragments<'a>(stroke: Stroke<'a>, hidden: &mut [[f64; 2]], mut emit: impl FnMut(Stroke<'a>)) {
    if hidden.is_empty() {
        emit(stroke);
        return;
    }
    hidden.sort_unstable_by(|a, b| a[0].total_cmp(&b[0]).then(a[1].total_cmp(&b[1])));
    let length = match stroke.geometry {
        Geometry::Line { from, to } => libm::hypot(to[0] - from[0], to[1] - from[1]),
        Geometry::Arc { radius_mm, sweep_rad, .. } => radius_mm * sweep_rad.abs(),
        Geometry::Triangle { .. } => return,
    };
    let pattern_length = stroke.dash_mm.iter().sum::<f64>() * if stroke.dash_mm.len().is_multiple_of(2) { 1.0 } else { 2.0 };
    let mut fragment = |first: f64, last: f64| {
        if first >= last {
            return;
        }
        let geometry = match stroke.geometry {
            Geometry::Line { from, to } => {
                let at = |t| if t == 1.0 { to } else { [from[0] + t * (to[0] - from[0]), from[1] + t * (to[1] - from[1])] };
                Geometry::Line { from: at(first), to: at(last) }
            }
            Geometry::Arc { center, radius_mm, start_rad, sweep_rad } => {
                Geometry::Arc { center, radius_mm, start_rad: start_rad + first * sweep_rad, sweep_rad: (last - first) * sweep_rad }
            }
            Geometry::Triangle { .. } => return,
        };
        let dash_phase_mm = if pattern_length > 0.0 { (stroke.dash_phase_mm + first * length).rem_euclid(pattern_length) } else { 0.0 };
        emit(Stroke { geometry, dash_phase_mm, ..stroke });
    };
    let mut cursor = 0.0_f64;
    for &[lo, hi] in hidden.iter() {
        fragment(cursor, lo);
        cursor = cursor.max(hi);
    }
    fragment(cursor, 1.0);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::font::FontStore;

    fn layout(dimension: LinearDimension) -> (Vec<Stroke<'static>>, PlacedText) {
        let fonts = FontStore::load_dirs(&[std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fonts")]).unwrap();
        let text_style = TextStyle { bold: DimensionStyle::default().bold, ..TextStyle::gost_regular(3.5) };
        let mut strokes = Vec::new();
        let face = fonts.resolve_style(&text_style).unwrap();
        let DimensionLayout { number, .. } =
            dimension.line().unwrap().layout([DimensionEnd::Arrow; 2], DimensionStyle::default(), 0.35, &text_style, face, &mut strokes);
        let frame = SheetRect { x: -200.0, y: -200.0, w: 400.0, h: 400.0 };
        let label = number.place(face, 0.35, frame, &[], &[], 0..usize::MAX, &mut strokes, &mut Vec::new()).unwrap();
        (strokes, label)
    }

    #[test]
    fn pattern_count_and_diameter_share_a_single_shelf() {
        let fonts = FontStore::load_dirs(&[std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fonts")]).unwrap();
        let style = DimensionStyle::default();
        let text_style = TextStyle::gost_regular(3.5);
        let face = fonts.resolve_style(&text_style).unwrap();
        let mut strokes = Vec::new();
        let hole = DiameterLine::Inside { center: [0.0; 2], radius_mm: 8.0, direction: [1.0, 0.0], placement: [20.0, 10.0], nominal_mm: 8.0 };
        let layout = hole.layout_holes(5, style, 0.35, &text_style, face, &mut strokes);
        assert_eq!(layout.number.label.text, "5 отв. ⌀8");
        assert_eq!(layout.arrows.len(), 1);
        let Geometry::Line { from, to } = strokes.last().unwrap().geometry else { panic!("expected shelf") };
        assert_eq!(from, [20.0, 10.0]);
        assert_eq!(to[1], from[1]);
        assert!(to[0] - from[0] > layout.number.label.width_mm);
    }

    #[test]
    fn reference_sizes_carry_an_asterisk_after_the_number() {
        let dimension = LinearDimension {
            anchors: [[0.0, 0.0], [40.0, 0.0]],
            direction: LinearDirection::Horizontal,
            placement: [0.0, 10.0],
            nominal_mm: 40.0,
            mark: LinearMark::Plain,
            reference: true,
        };
        let (_, label) = layout(dimension);
        assert_eq!(label.text, "40*");

        let ordinate = LinearDimension {
            anchors: [[0.0, 0.0], [40.0, 0.0]],
            direction: LinearDirection::Horizontal,
            placement: [0.0, 10.0],
            nominal_mm: 40.0,
            mark: LinearMark::Ordinate,
            reference: true,
        };
        let fonts = FontStore::load_dirs(&[std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fonts")]).unwrap();
        let text = TextStyle::gost_regular(3.5);
        let face = fonts.resolve_style(&text).unwrap();
        assert_eq!(ordinate.line().unwrap().ordinate_number(1, 40.0, DimensionStyle::default(), &text, face).label.text, "40*");

        let angular = AngularLine {
            center: [0.0; 2],
            radius_mm: 40.0,
            start_rad: 0.0,
            sweep_rad: std::f64::consts::FRAC_PI_4,
            extensions_from: [0.0; 2],
            from_zero: false,
            reference: true,
        };
        let mut strokes = Vec::new();
        let DimensionLayout { number, .. } = angular.layout(DimensionStyle::default(), 0.35, &text, face, &mut strokes);
        let frame = SheetRect { x: -200.0, y: -200.0, w: 400.0, h: 400.0 };
        let label = number.place(face, 0.35, frame, &[], &[], 0..usize::MAX, &mut strokes, &mut Vec::new()).unwrap();
        assert_eq!(label.text, "45°*");
    }

    #[test]
    fn radius_shelves_follow_the_shaded_sector_of_straight_dimensions() {
        let fonts = FontStore::load_dirs(&[std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fonts")]).unwrap();
        let style = TextStyle::gost_regular(3.5);
        let face = fonts.resolve_style(&style).unwrap();
        let frame = SheetRect { x: -100.0, y: -100.0, w: 200.0, h: 200.0 };
        assert!(straight_number_needs_shelf([1.0, -libm::sqrt(3.0)], 60.0));

        for (angle, shelf_rise) in [(-56.0_f64, None), (-65.0, Some(1.0)), (-72.0, Some(1.0)), (-89.0, Some(-1.0)), (70.0, None), (90.0, None)] {
            let (sin, cos) = libm::sincos(angle.to_radians());
            for line_style in [RadiusStyle::Short, RadiusStyle::Center, RadiusStyle::Jogged] {
                let line = RadiusLine {
                    center: [0.0; 2],
                    radius_mm: 50.0,
                    direction: [cos, sin],
                    placement: [15.0 * cos - sin, 15.0 * sin + cos],
                    nominal_mm: 50.0,
                    line_style,
                    corner: None,
                    sphere: SpherePrefix::None,
                };
                let mut strokes = Vec::new();
                let layout = line.layout(DimensionStyle::default(), 0.25, &style, face, &mut strokes);
                let before = strokes.len();
                let label = layout.number.place(face, 0.25, frame, &[], &[], 0..usize::MAX, &mut strokes, &mut Vec::new()).unwrap();
                assert_eq!(label.style.angle_deg == 0.0, shelf_rise.is_some(), "{angle}, {line_style:?}");
                if let Some(shelf_rise) = shelf_rise {
                    let [leader, shelf] = &strokes[before..] else { panic!("expected a leader and a shelf") };
                    let Geometry::Line { from, to: knee } = leader.geometry else { panic!("expected a straight leader") };
                    let Geometry::Line { from: shelf_start, to } = shelf.geometry else { panic!("expected a straight shelf") };
                    assert_eq!(knee, shelf_start);
                    assert_eq!(shelf_start[1], to[1]);
                    assert_eq!((knee[1] - from[1]).signum(), shelf_rise, "{angle}, {line_style:?}");
                    let [dx, dy] = std::array::from_fn(|i| (knee[i] - from[i]).abs());
                    assert!(dy >= style.height_mm - 1e-12 && (dx - dy).abs() < 1e-12, "{angle}, {line_style:?}");
                } else {
                    assert!((label.style.angle_deg - angle).abs() < 1e-12);
                }
            }
        }
    }

    #[test]
    fn a_jogged_radius_marks_the_apparent_center_with_a_right_angle() {
        let fonts = FontStore::load_dirs(&[std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fonts")]).unwrap();
        let style = TextStyle::gost_regular(3.5);
        let face = fonts.resolve_style(&style).unwrap();
        let line = RadiusLine {
            center: [0.0; 2],
            radius_mm: 70.0,
            direction: [1.0, 0.0],
            placement: [30.0, 8.0],
            nominal_mm: 70.0,
            line_style: RadiusStyle::Jogged,
            corner: None,
            sphere: SpherePrefix::None,
        };
        let mut strokes = Vec::new();
        let layout = line.layout(DimensionStyle::default(), 0.25, &style, face, &mut strokes);
        let Geometry::Line { from: before, to: after } = strokes[0].geometry else { panic!("expected the jog") };
        let Geometry::Line { from: knee, to: apparent } = strokes[1].geometry else { panic!("expected the tail") };
        assert_eq!(before[0], after[0]);
        assert_eq!(after, knee);
        assert_eq!(knee[1], apparent[1]);
        assert_ne!(apparent, line.center);
        assert_eq!(layout.arrows.len(), 1);
        let frame = SheetRect { x: -100.0, y: -100.0, w: 200.0, h: 200.0 };
        let label = layout.number.place(face, 0.25, frame, &[], &[], 0..usize::MAX, &mut strokes, &mut Vec::new()).unwrap();
        assert_eq!(label.text, "R70");
    }

    #[test]
    fn arc_length_uses_parallel_extensions_or_identifies_a_concentric_arc() {
        use std::f64::consts::{FRAC_PI_2, FRAC_PI_4, PI};

        let fonts = FontStore::load_dirs(&[std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fonts")]).unwrap();
        let style = TextStyle::gost_regular(3.5);
        let face = fonts.resolve_style(&style).unwrap();
        let mut line = ArcLengthLine {
            center: [0.0; 2],
            radius_mm: 30.0,
            source_radius_mm: 20.0,
            start_rad: FRAC_PI_4,
            sweep_rad: FRAC_PI_2,
            nominal_mm: 20.0 * FRAC_PI_2,
            concentric: true,
        };
        let mut strokes = Vec::new();
        let layout = line.layout(DimensionStyle::default(), 0.25, &style, face, &mut strokes);
        assert_eq!(layout.extension_lines, 2);
        for stroke in &strokes[..2] {
            let Geometry::Line { from, to } = stroke.geometry else { panic!("expected extension line") };
            assert!((from[0] - to[0]).abs() < 1e-12);
        }

        line.start_rad = -FRAC_PI_4;
        line.sweep_rad = PI + FRAC_PI_2;
        line.nominal_mm = line.source_radius_mm * line.sweep_rad;
        strokes.clear();
        let layout = line.layout(DimensionStyle::default(), 0.25, &style, face, &mut strokes);
        assert_eq!(layout.extension_lines, 3);
        let Geometry::Line { from, to } = strokes[2].geometry else { panic!("expected leader to the measured arc") };
        assert!((from[1] - 30.0).abs() < 1e-12 && (to[1] - 20.0).abs() < 1e-12);
        let frame = SheetRect { x: -50.0, y: -50.0, w: 100.0, h: 100.0 };
        let label = layout.number.place(face, 0.25, frame, &[], &[], 0..usize::MAX, &mut strokes, &mut Vec::new()).unwrap();
        let Geometry::Arc { center, radius_mm, .. } = strokes.last().unwrap().geometry else { panic!("expected an arc mark") };
        assert_eq!(label.text, "94,25");
        assert!((center[0] - label.anchor[0] - label.width_mm / 2.0).abs() < 1e-12);
        assert!(center[1] + radius_mm > label.anchor[1] + style.height_mm);
    }

    #[test]
    fn a_rotated_number_breaks_a_curved_centerline_in_both_sweep_directions() {
        let (sin, cos) = libm::sincos(std::f64::consts::FRAC_PI_4);
        let clearance = SheetClearance { anchor: [10.0, 0.0], sin, cos, bounds: [[-1.5, -2.0], [1.5, 2.0]] };
        for sign in [1.0, -1.0] {
            let mut fragments = Vec::new();
            let stroke = Stroke {
                element: DrawingElement::DimensionLine,
                geometry: Geometry::Arc { center: [0.0; 2], radius_mm: 10.0, start_rad: -sign, sweep_rad: 2.0 * sign },
                width_mm: 0.25,
                dash_mm: &[3.0, 2.0],
                dash_phase_mm: 0.0,
                round_caps: false,
            };
            break_centerline(stroke, std::slice::from_ref(&clearance), &mut Vec::new(), |fragment| fragments.push(fragment));
            let [a, b] = fragments.try_into().unwrap_or_else(|_| panic!("expected two arc fragments"));
            let Geometry::Arc { start_rad: start, sweep_rad: first, .. } = a.geometry else { panic!("expected an arc") };
            let Geometry::Arc { start_rad: restart, sweep_rad: second, .. } = b.geometry else { panic!("expected an arc") };
            assert_eq!(start, -sign);
            assert!((start + first) * sign < 0.0 && restart * sign > 0.0);
            assert!((restart + second - sign).abs() < 1e-12);
            assert!((b.dash_phase_mm - ((restart - start).abs() * 10.0).rem_euclid(5.0)).abs() < 1e-12);
        }
    }

    #[test]
    fn a_number_moves_off_solid_contours_and_neighboring_dimension_lines() {
        let fonts = FontStore::load_dirs(&[std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fonts")]).unwrap();
        let style = TextStyle { bold: DimensionStyle::default().bold, ..TextStyle::gost_regular(3.5) };
        let face = fonts.resolve_style(&style).unwrap();
        let frame = SheetRect { x: 0.0, y: 0.0, w: 100.0, h: 100.0 };
        let dimension = LinearDimension {
            anchors: [[10.0, 12.0], [50.0, 12.0]],
            direction: LinearDirection::Horizontal,
            placement: [30.0, 25.0],
            nominal_mm: 40.0,
            mark: LinearMark::Plain,
            reference: false,
        };
        let mut strokes = Vec::new();
        let DimensionLayout { number, .. } =
            dimension.line().unwrap().layout([DimensionEnd::Arrow; 2], DimensionStyle::default(), 0.35, &style, face, &mut strokes);
        let original = layout(LinearDimension { ..dimension }).1.anchor;
        let line = |x| line_stroke([x, 15.0], [x, 45.0], 0.35);
        let contour = [line(30.0)];
        strokes.push(line(34.0));
        let mut masks = Vec::new();
        let label = number.place(face, 0.35, frame, &contour, &[], 0..usize::MAX, &mut strokes, &mut masks).unwrap();
        assert_eq!(label.style.angle_deg, 0.0);
        assert_eq!(label.anchor[1], original[1]);
        assert!(label.anchor[0] < original[0]);
        assert_eq!(strokes.len(), 6);
        assert!(contour.iter().chain(&strokes).all(|stroke| !masks[0].crosses(stroke, &mut Vec::new())));

        let mut strokes = Vec::new();
        let DimensionLayout { number, .. } =
            dimension.line().unwrap().layout([DimensionEnd::Arrow; 2], DimensionStyle::default(), 0.35, &style, face, &mut strokes);
        let contour = [line_stroke([5.0, 28.0], [55.0, 28.0], 0.7)];
        let label = number.place(face, 0.35, frame, &contour, &[], 0..usize::MAX, &mut strokes, &mut Vec::new()).unwrap();
        assert!(label.anchor[1] != original[1]);
        assert_eq!(strokes.len(), 7);
    }

    #[test]
    fn standard_rules_drive_dimension_geometry_text_and_shelf() {
        let fonts = FontStore::load_dirs(&[std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fonts")]).unwrap();
        let text = TextStyle::gost_regular(3.5);
        let face = fonts.resolve_style(&text).unwrap();
        let frame = SheetRect { x: -100.0, y: -100.0, w: 200.0, h: 200.0 };
        let rules = DimensionStyle {
            extension_mm: Some(3.0),
            text_gap_mm: Some(2.0),
            arrow_gap_mm: Some(4.0),
            decimals: 1,
            rounding_mm: Some(0.5),
            shelf_angle_deg: 40.0,
            leader_angle_deg: 35.0,
            ..Default::default()
        };
        let dimension = LinearDimension {
            anchors: [[0., 0.], [8., 0.]],
            direction: LinearDirection::Horizontal,
            placement: [0., 10.],
            nominal_mm: 15.38,
            mark: LinearMark::Plain,
            reference: false,
        };
        let line = dimension.line().unwrap();
        let mut strokes = Vec::new();
        let layout = line.layout([DimensionEnd::Arrow; 2], rules, 0.35, &text, face, &mut strokes);
        assert!(matches!(strokes[0].geometry, Geometry::Line { to: [0., 13.], .. }));
        assert!(matches!(strokes[2].geometry, Geometry::Line { from: [0., 10.], to: [8., 10.] }));
        assert_eq!(layout.number.label.text, "15,5");
        assert_eq!(layout.number.label.anchor[1], 12.);
        assert_eq!(line.ordinate_number(1, 15.38, rules, &text, face).label.text, "15,5");

        let inclined = LinearDimension { anchors: [[0., 0.], [40., -40.]], direction: LinearDirection::Aligned, ..dimension };
        let mut strokes = Vec::new();
        let layout = inclined.line().unwrap().layout([DimensionEnd::Arrow; 2], rules, 0.35, &text, face, &mut strokes);
        let before = strokes.len();
        let label = layout.number.place(face, 0.35, frame, &[], &[], 0..usize::MAX, &mut strokes, &mut Vec::new()).unwrap();
        assert_eq!(label.style.angle_deg, 0.);
        let Geometry::Line { from, to } = strokes[before].geometry else { panic!("expected a shelf leader") };
        let angle = libm::atan2((to[1] - from[1]).abs(), (to[0] - from[0]).abs()).to_degrees();
        assert!((angle - rules.leader_angle_deg).abs() < 1e-12);
    }

    #[test]
    fn inside_arrows_need_a_clear_gap_on_paper() {
        for (span, outside) in [(5., true), (5.5, true), (6., false)] {
            let (strokes, _) = layout(LinearDimension {
                anchors: [[8., 10.], [9., 10. + span]],
                direction: LinearDirection::Vertical,
                placement: [12., 0.],
                nominal_mm: 5.,
                mark: LinearMark::Plain,
                reference: false,
            });
            let bases: Vec<_> = strokes
                .iter()
                .filter_map(|stroke| match stroke.geometry {
                    Geometry::Triangle { points } => Some(points[1][1]),
                    _ => None,
                })
                .collect();
            assert_eq!(bases, if outside { [7.5, 12.5 + span] } else { [12.5, 13.5] });
        }
    }

    #[test]
    fn short_dimensions_put_arrow_bases_outside_the_extension_lines() {
        let (strokes, label) = layout(LinearDimension {
            anchors: [[8.0, 10.0], [9.0, 14.0]],
            direction: LinearDirection::Vertical,
            placement: [12.0, 0.0],
            nominal_mm: 12.34,
            mark: LinearMark::Plain,
            reference: false,
        });
        assert_eq!(label.text, "12,34");
        assert_eq!(label.style.angle_deg, 90.0);
        assert_eq!(strokes.len(), 8);
        assert_eq!(label.element, DrawingElement::DimensionText);
        assert!(strokes[..2].iter().all(|s| s.element == DrawingElement::ExtensionLine));
        assert!(strokes[2..5].iter().all(|s| s.element == DrawingElement::DimensionLine));
        assert!(strokes[5..7].iter().all(|s| s.element == DrawingElement::DimensionArrow));
        assert_eq!(strokes[7].element, DrawingElement::DimensionLine);
        assert!(matches!(strokes[0].geometry, Geometry::Line { from: [8.0, 10.0], to: [13.75, 10.0] }));
        assert!(matches!(strokes[1].geometry, Geometry::Line { from: [9.0, 14.0], to: [13.75, 14.0] }));
        assert!(matches!(strokes[2].geometry, Geometry::Line { from: [12.0, 10.0], to: [12.0, 14.0] }));
        assert!(matches!(strokes[3].geometry, Geometry::Line { from: [12.0, 5.0], to: [12.0, 7.5] }));
        assert!(matches!(strokes[4].geometry, Geometry::Line { from: [12.0, 16.5], to: [12.0, 19.0] }));
        assert!(matches!(strokes[5].geometry, Geometry::Triangle { points: [[12.0, 10.0], [12.5, 7.5], [11.5, 7.5]] }));
        assert!(matches!(strokes[6].geometry, Geometry::Triangle { points: [[12.0, 14.0], [12.5, 16.5], [11.5, 16.5]] }));
    }

    #[test]
    fn a_long_number_goes_on_a_shelf_even_when_the_arrows_fit() {
        let (strokes, label) = layout(LinearDimension {
            anchors: [[10.0, 10.0], [18.0, 10.0]],
            direction: LinearDirection::Horizontal,
            placement: [14.0, 12.0],
            nominal_mm: 1234.56,
            mark: LinearMark::Plain,
            reference: false,
        });
        assert_eq!(label.text, "1234,56");
        assert!(matches!(strokes[2].geometry, Geometry::Line { from: [12.5, 12.0], to: [15.5, 12.0] }));
        let Geometry::Line { from, to: knee } = strokes[5].geometry else { panic!("expected a leader") };
        assert_eq!(from, [14.0, 12.0]);
        let Geometry::Line { from, to } = strokes[6].geometry else { panic!("expected a shelf") };
        assert_eq!(from, knee);
        assert_eq!(from[1], to[1]);
        assert!(label.anchor[0] > from[0] && label.anchor[0] + label.width_mm < to[0]);
        assert!(label.anchor[1] > from[1]);
    }

    #[test]
    fn a_steep_descending_dimension_uses_a_horizontal_shelf() {
        let (_, label) = layout(LinearDimension {
            anchors: [[10.0, 30.0], [15.0, 10.0]],
            direction: LinearDirection::Aligned,
            placement: [18.0, 24.0],
            nominal_mm: 20.62,
            mark: LinearMark::Plain,
            reference: false,
        });
        assert_eq!(label.style.angle_deg, 0.0);
    }

    #[test]
    fn the_dimension_line_stops_at_the_inner_arrow_bases() {
        let (strokes, _) = layout(LinearDimension {
            anchors: [[10.0, 10.0], [18.0, 8.0]],
            direction: LinearDirection::Horizontal,
            placement: [0.0, 12.0],
            nominal_mm: 8.0,
            mark: LinearMark::Plain,
            reference: false,
        });
        assert_eq!(strokes.len(), 5);
        assert!(matches!(strokes[2].geometry, Geometry::Line { from: [12.5, 12.0], to: [15.5, 12.0] }));
    }

    #[test]
    fn aligned_dimensions_follow_the_segment_and_keep_paper_sizes() {
        for end in [[12.0, 16.0], [6.0, 8.0]] {
            let (strokes, label) = layout(LinearDimension {
                anchors: [end, [0.0, 0.0]],
                direction: LinearDirection::Aligned,
                placement: [4.0, -3.0],
                nominal_mm: 40.0,
                mark: LinearMark::Plain,
                reference: false,
            });
            assert_eq!(label.text, "40");
            assert_eq!(label.style.height_mm, 3.5);
            assert!(label.style.angle_deg > 53.0 && label.style.angle_deg < 54.0);
            let Geometry::Triangle { points } = strokes[3].geometry else { panic!("expected an arrowhead") };
            for ([x, y], [expected_x, expected_y]) in points.into_iter().zip([[4.0, -3.0], [5.9, -1.3], [5.1, -0.7]]) {
                assert!((x - expected_x).abs() < 1e-12 && (y - expected_y).abs() < 1e-12);
            }
        }
    }

    #[test]
    fn small_fillet_corner_radius_uses_sharp_corner_and_optional_shelf() {
        let fonts = FontStore::load_dirs(&[std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fonts")]).unwrap();
        let style = TextStyle::gost_regular(3.5);
        let face = fonts.resolve_style(&style).unwrap();
        let frame = SheetRect { x: 0.0, y: 0.0, w: 100.0, h: 100.0 };

        // Inclined leader (fig. 47 left).
        let inclined = RadiusLine {
            center: [19.5, 19.5],
            radius_mm: 0.5,
            direction: [libm::sqrt(0.5), libm::sqrt(0.5)],
            placement: [35.0, 35.0],
            nominal_mm: 0.5,
            line_style: RadiusStyle::Short,
            corner: Some([20.0, 20.0]),
            sphere: SpherePrefix::None,
        };
        let mut strokes = Vec::new();
        let layout = inclined.layout(DimensionStyle::default(), 0.25, &style, face, &mut strokes);
        let Geometry::Triangle { points } = strokes[1].geometry else { panic!("expected arrow") };
        assert_eq!(points[0], [20.0, 20.0]);
        let label = layout.number.place(face, 0.25, frame, &[], &[], 0..usize::MAX, &mut strokes, &mut Vec::new()).unwrap();
        assert_eq!(label.text, "R0,5");
        assert!((label.style.angle_deg - 45.0).abs() < 1e-9);

        // Short leader triggers horizontal shelf (fig. 47 right).
        let short = RadiusLine { placement: [24.0, 24.0], ..inclined };
        let mut strokes = Vec::new();
        let layout = short.layout(DimensionStyle::default(), 0.25, &style, face, &mut strokes);
        let label = layout.number.place(face, 0.25, frame, &[], &[], 0..usize::MAX, &mut strokes, &mut Vec::new()).unwrap();
        assert_eq!(label.text, "R0,5");
        assert_eq!(label.style.angle_deg, 0.0);
    }

    #[test]
    fn shared_radius_connects_equal_radii_to_one_shelf() {
        let fonts = FontStore::load_dirs(&[std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fonts")]).unwrap();
        let style = TextStyle::gost_regular(3.5);
        let face = fonts.resolve_style(&style).unwrap();
        let frame = SheetRect { x: 0.0, y: 0.0, w: 100.0, h: 100.0 };

        for (tips, label_name) in [([[20.0, 20.0], [50.0, 20.0]], "two-sided"), ([[15.0, 20.0], [20.0, 15.0]], "one-sided")] {
            let shared = SharedRadiusLine { tips: tips.to_vec(), placement: [35.0, 35.0], nominal_mm: 5.0 };
            let mut strokes = Vec::new();
            let layout = shared.layout(DimensionStyle::default(), 0.25, &style, face, &mut strokes);
            assert_eq!(layout.arrows.len(), 2, "{label_name}");
            let label = layout.number.place(face, 0.25, frame, &[], &[], 0..usize::MAX, &mut strokes, &mut Vec::new()).unwrap();
            assert_eq!(label.text, "R5", "{label_name}");
            assert_eq!(label.style.angle_deg, 0.0, "{label_name}");
        }
    }

    #[test]
    fn diameter_inside_offsets_from_center_and_uses_outside_arrows_when_small() {
        let fonts = FontStore::load_dirs(&[std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fonts")]).unwrap();
        let style = TextStyle::gost_regular(3.5);
        let face = fonts.resolve_style(&style).unwrap();
        let frame = SheetRect { x: -100.0, y: -100.0, w: 200.0, h: 200.0 };

        // GOST 2.307-2011 cl. 5.25: number inside circle is offset away from center.
        let inside = DiameterLine::Inside { center: [0.0, 0.0], radius_mm: 20.0, direction: [1.0, 0.0], placement: [2.0, 0.0], nominal_mm: 40.0 };
        let mut strokes = Vec::new();
        let layout = inside.layout(SpherePrefix::None, DimensionStyle::default(), 0.25, &style, face, &mut strokes);
        let label = layout.number.place(face, 0.25, frame, &[], &[], 0..usize::MAX, &mut strokes, &mut Vec::new()).unwrap();
        assert_eq!(label.text, "⌀40");
        assert!(label.anchor[0] > 0.0, "label must not straddle center: {:?}", label.anchor);

        // Small diameter (fig. 37): arrows placed outside pointing inward.
        let small = DiameterLine::Inside { center: [0.0, 0.0], radius_mm: 2.0, direction: [1.0, 0.0], placement: [12.0, 0.0], nominal_mm: 4.0 };
        let mut strokes = Vec::new();
        let layout = small.layout(SpherePrefix::None, DimensionStyle::default(), 0.25, &style, face, &mut strokes);
        assert_eq!(layout.arrows.len(), 2);
        let label = layout.number.place(face, 0.25, frame, &[], &[], 0..usize::MAX, &mut strokes, &mut Vec::new()).unwrap();
        assert_eq!(label.text, "⌀4");
        assert!(label.anchor[0] > 2.0);
    }

    #[test]
    fn diameter_broken_extends_past_center_and_stepped_reads_from_right() {
        let fonts = FontStore::load_dirs(&[std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fonts")]).unwrap();
        let style = TextStyle::gost_regular(3.5);
        let face = fonts.resolve_style(&style).unwrap();
        let frame = SheetRect { x: -100.0, y: -100.0, w: 200.0, h: 200.0 };

        // GOST 2.307-2011 cl. 5.18a, fig. 22.
        let broken = DiameterLine::Broken { center: [0.0, 0.0], radius_mm: 20.0, direction: [1.0, 0.0], placement: [10.0, 0.0], nominal_mm: 40.0 };
        let mut strokes = Vec::new();
        let layout = broken.layout(SpherePrefix::None, DimensionStyle::default(), 0.25, &style, face, &mut strokes);
        assert_eq!(layout.arrows.len(), 1);
        let Geometry::Line { from, to } = strokes[0].geometry else { panic!("expected broken diameter line") };
        assert!(from[0] < 0.0 && to[0] > 0.0, "broken diameter line must cross past center: {from:?} -> {to:?}");
        let label = layout.number.place(face, 0.25, frame, &[], &[], 0..usize::MAX, &mut strokes, &mut Vec::new()).unwrap();
        assert_eq!(label.text, "⌀40");

        let d = libm::sqrt(0.5);
        let broken_diag =
            DiameterLine::Broken { center: [0.0, 0.0], radius_mm: 20.5, direction: [d, -d], placement: [14.0, -14.0], nominal_mm: 82.0 };
        let mut strokes = Vec::new();
        let layout = broken_diag.layout(SpherePrefix::None, DimensionStyle::default(), 0.25, &style, face, &mut strokes);
        let mut solid = Vec::new();
        for r in [6.0_f64, 18.0, 20.5] {
            for i in 0..64 {
                let a0 = (i as f64) * std::f64::consts::TAU / 64.0;
                let a1 = ((i + 1) as f64) * std::f64::consts::TAU / 64.0;
                solid.push(line_stroke(circular_point([0.0, 0.0], a0, r), circular_point([0.0, 0.0], a1, r), 0.5));
            }
        }
        let label = layout.number.place(face, 0.25, frame, &solid, &[], 0..usize::MAX, &mut strokes, &mut Vec::new()).unwrap();
        assert!((label.style.angle_deg + 45.0).abs() < 1e-6, "broken diag got {}", label.style.angle_deg);

        // GOST 2.307-2011 cl. 5.51, fig. 69.
        let stepped = DiameterLine::Stepped { tip: [30.0, 20.0], normal: [0.0, 1.0], placement: [30.0, 45.0], nominal_mm: 72.0 };
        let mut strokes = Vec::new();
        let layout = stepped.layout(SpherePrefix::None, DimensionStyle::default(), 0.25, &style, face, &mut strokes);
        assert_eq!(layout.arrows.len(), 1);
        let label = layout.number.place(face, 0.25, frame, &[], &[], 0..usize::MAX, &mut strokes, &mut Vec::new()).unwrap();
        assert_eq!(label.text, "⌀72");
        assert!((label.style.angle_deg - 90.0).abs() < 1e-9);
    }

    #[test]
    fn shelf_avoids_crossing_other_dimension_lines_and_forbidden_view_rects() {
        let fonts = FontStore::load_dirs(&[std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fonts")]).unwrap();
        let style = TextStyle::gost_regular(3.5);
        let face = fonts.resolve_style(&style).unwrap();
        let frame = SheetRect { x: -100.0, y: -100.0, w: 200.0, h: 200.0 };

        let dim = LinearDimension {
            anchors: [[0.0, 0.0], [4.0, 0.0]],
            direction: LinearDirection::Horizontal,
            placement: [2.0, 10.0],
            nominal_mm: 4.0,
            mark: LinearMark::Plain,
            reference: false,
        };
        let mut strokes = vec![line_stroke([0.0, 12.0], [20.0, 12.0], 0.25)];
        let own_start = strokes.len();
        let layout = dim.line().unwrap().layout([DimensionEnd::Arrow; 2], DimensionStyle::default(), 0.25, &style, face, &mut strokes);
        let label = layout.number.place(face, 0.25, frame, &[], &[], own_start..strokes.len(), &mut strokes, &mut Vec::new()).unwrap();
        assert!(
            label.anchor[1] < 10.0 || (label.anchor[1] > 10.0 && label.anchor[1] + label.style.height_mm > 12.0 || label.style.angle_deg == 0.0),
            "expected number to avoid crossing y=12: {:?}",
            label.anchor
        );

        let rect = SheetRect { x: 25.0, y: -10.0, w: 30.0, h: 30.0 };
        assert!(stroke_intersects_rect(line_stroke([10.0, 0.0], [30.0, 0.0], 0.25), rect));
        assert!(!stroke_intersects_rect(line_stroke([10.0, 0.0], [20.0, 0.0], 0.25), rect));
    }

    #[test]
    fn direct_slope_stays_on_the_segment_without_a_fallback_shelf() {
        let fonts = FontStore::load_dirs(&[std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fonts")]).unwrap();
        let style = TextStyle::gost_regular(3.5);
        let face = fonts.resolve_style(&style).unwrap();
        let frame = SheetRect { x: -100.0, y: -100.0, w: 200.0, h: 200.0 };
        let mut strokes = Vec::new();
        let mut layout = |end, placement| {
            let line = SlopeLine { tip: [0.0; 2], placement, gradient: 0.05, rises_right: true, baseline: Some([[0.0; 2], end]) };
            line.layout(SlopeFormat::Ratio, DimensionStyle::default(), 0.25, &style, face, &mut strokes)
        };
        assert!(layout([2.0, 0.1], [1.0, 0.0]).is_none());
        let mut masks = Vec::new();
        let mut marks = Vec::new();
        let mut place = || layout([40.0, 2.0], [100.0, 5.0]).unwrap().number.place(face, 0.25, frame, &[], &[], 0..0, &mut marks, &mut masks);
        let label = place().unwrap();
        assert!(label.anchor[0] > 0.0 && label.anchor[0] + label.width_mm < 40.0);
        assert!(label.style.angle_deg > 0.0);
        assert!(place().is_none());
        assert!(strokes.is_empty() && marks.is_empty());
    }

    #[test]
    fn slope_sign_follows_the_surface_and_survives_placement() {
        let fonts = FontStore::load_dirs(&[std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fonts")]).unwrap();
        let style = TextStyle::gost_regular(3.5);
        let face = fonts.resolve_style(&style).unwrap();
        let frame = SheetRect { x: -100.0, y: -100.0, w: 200.0, h: 200.0 };
        for (format, expected) in
            [(SlopeFormat::Ratio, "1:20"), (SlopeFormat::Percent, "5%"), (SlopeFormat::PerMille, "50‰"), (SlopeFormat::Taper, "1:20")]
        {
            for rises_right in [false, true] {
                let line = SlopeLine { tip: [0.0; 2], placement: [20.0; 2], gradient: 0.05, rises_right, baseline: None };
                let mut strokes = Vec::new();
                let layout = line.layout(format, DimensionStyle::default(), 0.25, &style, face, &mut strokes);
                let layout = layout.unwrap();
                let mut marks = Vec::new();
                let label = layout.number.place(face, 0.25, frame, &strokes, &[], 0..strokes.len(), &mut marks, &mut Vec::new()).unwrap();
                let symbols = if format == SlopeFormat::Taper { ['⌲', '\u{e031}'] } else { ['⌳', '\u{e030}'] };
                let symbol = symbols[usize::from(rises_right)];
                assert_eq!(label.text, format!("{symbol}{expected}"));
                assert!(marks.is_empty());
            }
        }
    }

    #[test]
    fn sphere_square_and_rect_section_format_gost_symbols() {
        let fonts = FontStore::load_dirs(&[std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fonts")]).unwrap();
        let style = TextStyle::gost_regular(3.5);
        let face = fonts.resolve_style(&style).unwrap();
        let frame = SheetRect { x: -100.0, y: -100.0, w: 200.0, h: 200.0 };

        let sphere_r = RadiusLine {
            center: [0.0, 0.0],
            radius_mm: 12.0,
            direction: [1.0, 0.0],
            placement: [20.0, 0.0],
            nominal_mm: 12.0,
            line_style: RadiusStyle::Short,
            corner: None,
            sphere: SpherePrefix::Symbol,
        };
        let mut strokes = Vec::new();
        let layout = sphere_r.layout(DimensionStyle::default(), 0.25, &style, face, &mut strokes);
        let label = layout.number.place(face, 0.25, frame, &[], &[], 0..usize::MAX, &mut strokes, &mut Vec::new()).unwrap();
        assert_eq!(label.text, "○R12");

        let sphere_d = DiameterLine::Outside(LinearDimension {
            anchors: [[0.0, -9.0], [0.0, 9.0]],
            direction: LinearDirection::Vertical,
            placement: [-15.0, 0.0],
            nominal_mm: 18.0,
            mark: LinearMark::Plain,
            reference: false,
        });
        let mut strokes = Vec::new();
        let layout = sphere_d.layout(SpherePrefix::Word, DimensionStyle::default(), 0.25, &style, face, &mut strokes);
        let label = layout.number.place(face, 0.25, frame, &[], &[], 0..usize::MAX, &mut strokes, &mut Vec::new()).unwrap();
        assert_eq!(label.text, "Сфера ⌀18");

        let square = LinearDimension {
            anchors: [[0.0, -15.0], [0.0, 15.0]],
            direction: LinearDirection::Vertical,
            placement: [-15.0, 0.0],
            nominal_mm: 30.0,
            mark: LinearMark::Square,
            reference: false,
        };
        let mut strokes = Vec::new();
        let layout = square.line().unwrap().layout([DimensionEnd::Arrow; 2], DimensionStyle::default(), 0.25, &style, face, &mut strokes);
        let label = layout.number.place(face, 0.25, frame, &[], &[], 0..usize::MAX, &mut strokes, &mut Vec::new()).unwrap();
        assert_eq!(label.text, "□30");

        let rect_ab = RectSectionLine { tip: [0.0, 0.0], placement: [20.0, 20.0], first_side_mm: 200.0, second_side_mm: 400.0 };
        let mut strokes = Vec::new();
        let layout = rect_ab.layout(DimensionStyle::default(), 0.25, &style, face, &mut strokes);
        let label = layout.number.place(face, 0.25, frame, &[], &[], 0..usize::MAX, &mut strokes, &mut Vec::new()).unwrap();
        assert_eq!(label.text, "200×400");

        let rect_ba = RectSectionLine { tip: [0.0, 0.0], placement: [20.0, 20.0], first_side_mm: 400.0, second_side_mm: 200.0 };
        let mut strokes = Vec::new();
        let layout = rect_ba.layout(DimensionStyle::default(), 0.25, &style, face, &mut strokes);
        let label = layout.number.place(face, 0.25, frame, &[], &[], 0..usize::MAX, &mut strokes, &mut Vec::new()).unwrap();
        assert_eq!(label.text, "400×200");
    }

    #[test]
    fn tuned_dimension_and_leader_rules_apply_uniformly() {
        let fonts = FontStore::load_dirs(&[std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fonts")]).unwrap();
        let text_style = TextStyle { bold: true, ..TextStyle::gost_regular(3.5) };
        let face = fonts.resolve_style(&text_style).unwrap();
        let frame = SheetRect { x: -100.0, y: -100.0, w: 200.0, h: 200.0 };

        // Baseline for integers and decimal commas stays tightly seated without jumping by the comma descender.
        let mut ys = Vec::new();
        for nominal in [25.0, 26.85] {
            let dim = LinearDimension {
                anchors: [[0.0, 0.0], [30.0, 0.0]],
                direction: LinearDirection::Horizontal,
                placement: [15.0, 10.0],
                nominal_mm: nominal,
                mark: LinearMark::Plain,
                reference: false,
            };
            let mut strokes = Vec::new();
            let layout = dim.line().unwrap().layout([DimensionEnd::Arrow; 2], DimensionStyle::default(), 0.25, &text_style, face, &mut strokes);
            let label = layout.number.place(face, 0.25, frame, &[], &[], 0..strokes.len(), &mut strokes, &mut Vec::new()).unwrap();
            ys.push(label.anchor[1]);
        }
        assert!((ys[1] - ys[0]).abs() < 0.05, "expected consistent baseline height: {ys:?}");

        // Extension gap shifts extension line start off the contour, and Tick draws a 45° diagonal mark.
        let dim = LinearDimension {
            anchors: [[0.0, 0.0], [4.0, 0.0]],
            direction: LinearDirection::Horizontal,
            placement: [2.0, 10.0],
            nominal_mm: 4.0,
            mark: LinearMark::Plain,
            reference: false,
        };
        let style = DimensionStyle {
            extension_gap_mm: 1.0,
            outside_arrow_tail_mm: Some(3.0),
            chain_tight_end: ChainTightEnd::Tick,
            dot_diameter_mm: Some(2.0),
            ..Default::default()
        };
        let mut strokes = Vec::new();
        let _ = dim.line().unwrap().layout([DimensionEnd::Arrow, DimensionEnd::Dot], style, 0.25, &text_style, face, &mut strokes);
        assert!(matches!(strokes[0].geometry, Geometry::Line { from: [0.0, 1.0], .. }));
        let tick =
            strokes.iter().find(|s| s.element == DrawingElement::DimensionArrow && matches!(s.geometry, Geometry::Line { from, to } if from != to));
        assert!(tick.is_some(), "expected 45-degree tick stroke for ChainTightEnd::Tick");

        // Independent LeaderStyle controls gap, overruns, min shelf length, and dot ending.
        let leaders = LeaderStyle {
            text_gap_mm: Some(1.5),
            shelf_overrun_left_mm: Some(2.0),
            shelf_overrun_right_mm: Some(4.0),
            min_shelf_length_mm: 20.0,
            ending: LeaderEnding::Dot,
            dot_diameter_mm: Some(1.4),
        };
        let shared = SharedRadiusLine { tips: vec![[0.0, 0.0]], placement: [15.0, 10.0], nominal_mm: 5.0 };
        let mut strokes = Vec::new();
        let layout = shared.layout_with_leaders(DimensionStyle::default(), leaders, 0.25, &text_style, face, &mut strokes);
        assert!(strokes.iter().any(|s| s.element == DrawingElement::DimensionArrow && s.round_caps && s.width_mm == 1.4));
        let shelf = strokes.iter().find_map(|s| match s.geometry {
            Geometry::Line { from, to } if (from[1] - 10.0).abs() < 1e-9 && (to[1] - 10.0).abs() < 1e-9 => Some((to[0] - from[0]).abs()),
            _ => None,
        });
        assert!((shelf.unwrap() - 20.0).abs() < 1e-9);
        assert!((layout.number.label.anchor[1] - 11.5).abs() < 1e-9);

        // Broken diameter honors explicit broken_past_center_mm.
        let broken = DiameterLine::Broken { center: [0.0, 0.0], radius_mm: 20.0, direction: [1.0, 0.0], placement: [10.0, 0.0], nominal_mm: 40.0 };
        let mut strokes = Vec::new();
        let _ = broken.layout(
            SpherePrefix::None,
            DimensionStyle { broken_past_center_mm: Some(9.0), ..Default::default() },
            0.25,
            &text_style,
            face,
            &mut strokes,
        );
        assert!(matches!(strokes[0].geometry, Geometry::Line { from: [-9.0, 0.0], .. }));
    }

    #[test]
    fn hole_group_outside_callout_draws_fig61_vertical_and_horizontal() {
        let fonts = FontStore::load_dirs(&[std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fonts")]).unwrap();
        let text_style = TextStyle::gost_regular(3.5);
        let face = fonts.resolve_style(&text_style).unwrap();
        let style = DimensionStyle::default();
        let leaders = LeaderStyle {
            text_gap_mm: Some(1.2),
            shelf_overrun_left_mm: Some(1.5),
            shelf_overrun_right_mm: Some(2.5),
            min_shelf_length_mm: 40.0,
            ..Default::default()
        };

        // Vertical dimension (horizontal hole walls, as in GOST 2.307-2011 fig. 61).
        let vertical = DiameterLine::Outside(LinearDimension {
            anchors: [[10.0, 20.0], [10.0, 30.0]],
            direction: LinearDirection::Vertical,
            placement: [22.0, 42.0],
            nominal_mm: 10.0,
            mark: LinearMark::Plain,
            reference: false,
        });
        let mut strokes = Vec::new();
        let layout = vertical.layout_holes_with_leaders(8, style, leaders, 0.25, &text_style, face, &mut strokes);
        assert_eq!(layout.extension_lines, 2);
        assert_eq!(layout.arrows.len(), 2);
        assert_eq!(layout.number.label.text, "8 отв. ⌀10");
        assert!((layout.number.label.anchor[1] - 43.2).abs() < 1e-9);
        let shelf = strokes.iter().find_map(|s| match s.geometry {
            Geometry::Line { from, to }
                if s.element == DrawingElement::DimensionLine && (from[1] - 42.0).abs() < 1e-9 && (to[1] - 42.0).abs() < 1e-9 =>
            {
                Some((to[0] - from[0]).abs())
            }
            _ => None,
        });
        assert!((shelf.unwrap() - 40.0).abs() < 1e-9);

        // Horizontal dimension (vertical hole walls, e.g. unrotated Top/Bottom section).
        let horizontal = DiameterLine::Outside(LinearDimension {
            anchors: [[19.0, 0.0], [29.0, 0.0]],
            direction: LinearDirection::Horizontal,
            placement: [45.0, 12.0],
            nominal_mm: 10.0,
            mark: LinearMark::Plain,
            reference: false,
        });
        let mut strokes = Vec::new();
        let layout = horizontal.layout_holes_with_leaders(8, style, leaders, 0.25, &text_style, face, &mut strokes);
        assert_eq!(layout.extension_lines, 2);
        assert_eq!(layout.arrows.len(), 2);
        assert_eq!(layout.number.label.text, "8 отв. ⌀10");
        let shelf = strokes
            .iter()
            .filter_map(|s| match s.geometry {
                Geometry::Line { from, to }
                    if s.element == DrawingElement::DimensionLine && (from[1] - 12.0).abs() < 1e-9 && (to[1] - 12.0).abs() < 1e-9 =>
                {
                    Some((to[0] - from[0]).abs())
                }
                _ => None,
            })
            .fold(0.0_f64, f64::max);
        assert!((shelf - 40.0).abs() < 1e-9);
    }
}
