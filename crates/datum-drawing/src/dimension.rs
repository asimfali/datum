//! Dimension geometry shared by drawing preview and PDF export.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::font::{FontFace, TextStyle};
use crate::pdf::{Geometry, Stroke};
use crate::sheet::{Align, DimensionArrow, DimensionStyle, PlacedText, SheetRect};

/// Direction of measurement on the sheet.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LinearDirection {
    Horizontal,
    Vertical,
    Aligned,
}

/// A resolved dimension. Positions are in sheet millimetres and the nominal is in model millimetres.
pub struct LinearDimension {
    pub anchors: [[f64; 2]; 2],
    pub direction: LinearDirection,
    pub placement: [f64; 2],
    pub nominal_mm: f64,
}

/// A selected sector between two straight edges, in sheet millimetres and radians.
pub struct AngularLine {
    pub center: [f64; 2],
    pub radius_mm: f64,
    pub start_rad: f64,
    pub sweep_rad: f64,
    pub extensions_from: [f64; 2],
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

/// A radius resolved on the sheet, with an exact model nominal.
pub struct RadiusLine {
    pub center: [f64; 2],
    pub radius_mm: f64,
    pub direction: [f64; 2],
    pub placement: [f64; 2],
    pub nominal_mm: f64,
    pub line_style: RadiusStyle,
}

fn length_text(nominal_mm: f64) -> String {
    format!("{nominal_mm:.2}").trim_end_matches('0').trim_end_matches('.').replace('.', ",")
}

pub fn extension_overrun_mm(text_height_mm: f64) -> f64 {
    (text_height_mm / 2.0).clamp(1.0, 5.0)
}

pub fn text_gap_mm(text_height_mm: f64) -> f64 {
    text_height_mm / 3.0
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
}

impl LinearDimension {
    pub fn line(&self) -> Option<DimensionLine> {
        let [mut a, mut b] = self.anchors;
        let mut delta = [b[0] - a[0], b[1] - a[1]];
        if match self.direction {
            LinearDirection::Horizontal => delta[0] < 0.0,
            LinearDirection::Vertical => delta[1] < 0.0,
            LinearDirection::Aligned => delta[0] < 0.0 || (delta[0] == 0.0 && delta[1] < 0.0),
        } {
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
        })
    }
}

impl DimensionLine {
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
        let Self { anchors, tips, along, span, nominal_mm } = *self;
        let normal = [-along[1], along[0]];
        let offset = |[x, y]: [f64; 2], along_mm: f64, normal_mm: f64| {
            [x + along_mm * along[0] + normal_mm * normal[0], y + along_mm * along[1] + normal_mm * normal[1]]
        };
        let mut extension_lines = 0;
        let mut line = |from, to| {
            if from != to {
                line_segment(strokes, from, to, width_mm);
            }
        };

        let overrun = extension_overrun_mm(text_style.height_mm);
        for (anchor, tip) in anchors.into_iter().zip(tips) {
            let level = (tip[0] - anchor[0]) * normal[0] + (tip[1] - anchor[1]) * normal[1];
            let end = if level < 0.0 { -overrun } else { overrun };
            let end = offset(tip, 0.0, end);
            line(anchor, end);
            extension_lines += usize::from(anchor != end);
        }

        let length = style.arrow_length_mm;
        let outside = span < 2.0 * length;
        let inset = if outside { -length } else { length };
        let signs = [1.0, -1.0];
        let bases: [_; 2] = std::array::from_fn(|i| offset(tips[i], signs[i] * inset, 0.0));
        let [from, to] = std::array::from_fn(|i| if outside || !matches!(ends[i], DimensionEnd::Arrow) { tips[i] } else { bases[i] });
        line(from, to);
        if outside {
            let [left, right] = bases;
            let tails = [(offset(left, -length / 2.0, 0.0), left), (right, offset(right, length / 2.0, 0.0))];
            for (end, (from, to)) in ends.into_iter().zip(tails) {
                if matches!(end, DimensionEnd::Arrow) {
                    line(from, to);
                }
            }
        }

        let text = length_text(nominal_mm);
        let label_width = face.measure_width_mm(&text, text_style.height_mm, text_style.width_factor);
        let gap = text_gap_mm(text_style.height_mm);
        let angle_deg = libm::atan2(along[1], along[0]).to_degrees();
        let mut arrows = [None; 2];
        for (i, ((end, tip), base)) in ends.into_iter().zip(tips).zip(bases).enumerate() {
            match end {
                DimensionEnd::Dot => {
                    strokes.push(Stroke {
                        geometry: Geometry::Line { from: tip, to: tip },
                        width_mm: style.arrow_width_mm,
                        dash_mm: &[],
                        dash_phase_mm: 0.0,
                        round_caps: true,
                    });
                    continue;
                }
                DimensionEnd::SharedDot => continue,
                DimensionEnd::Arrow => {}
            }
            arrows[i] = Some(draw_arrow(strokes, tip, base, along, signs[i] * inset, style, width_mm));
        }

        let number = DimensionNumber {
            label: PlacedText {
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
            slide_along_line: true,
            arc_mark: false,
            needs_shelf: straight_number_needs_shelf(along),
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
            strokes.push(Stroke { geometry: Geometry::Triangle { points }, width_mm, dash_mm: &[], dash_phase_mm: 0.0, round_caps: false });
        }
        DimensionArrow::OutlineTriangle => {
            let [tip, left, right] = points;
            for (from, to) in [(tip, left), (left, right), (right, tip)] {
                line_segment(strokes, from, to, width_mm);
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
    pub fn layout(
        &self,
        style: DimensionStyle,
        width_mm: f64,
        text_style: &TextStyle,
        face: &FontFace,
        strokes: &mut Vec<Stroke<'static>>,
    ) -> DimensionLayout {
        let Self { center, radius_mm, start_rad, sweep_rad, extensions_from } = *self;
        let point = |angle, radius| circular_point(center, angle, radius);
        let angles = [start_rad, start_rad + sweep_rad];
        let overrun = extension_overrun_mm(text_style.height_mm);
        let mut extension_lines = 0;
        for (angle, from) in angles.into_iter().zip(extensions_from) {
            let to = radius_mm + if from > radius_mm { -overrun } else { overrun };
            if from != to {
                line_segment(strokes, point(angle, from), point(angle, to.max(0.0)), width_mm);
                extension_lines += 1;
            }
        }
        let arc = DimensionArc { center, radius_mm, start_rad, sweep_rad };
        arc.layout(style, width_mm, text_style, face, strokes, CircularNumber { text: angle_text(sweep_rad), extension_lines, arc_side: None })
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
        let overrun = extension_overrun_mm(text_style.height_mm);
        let bisector = [libm::cos(middle), libm::sin(middle)];
        for (anchor, end) in [start_rad, start_rad + sweep_rad].into_iter().zip([arc.start_rad, arc.start_rad + arc.sweep_rad]) {
            let direction = if parallel { bisector } else { [libm::cos(end), libm::sin(end)] };
            let from = point(anchor, source_radius_mm);
            let to = point(end, radius_mm);
            let reach = if !parallel && radius_mm < source_radius_mm { overrun.min(radius_mm) } else { overrun };
            let distance = reach.copysign(radius_mm - source_radius_mm);
            let to = std::array::from_fn(|i| to[i] + direction[i] * distance);
            line_segment(strokes, from, to, width_mm);
        }
        let disambiguate = !parallel && concentric;
        if disambiguate {
            line_segment(strokes, point(middle, radius_mm), point(middle, source_radius_mm), width_mm);
        }
        arc.layout(
            style,
            width_mm,
            text_style,
            face,
            strokes,
            CircularNumber {
                text: length_text(nominal_mm),
                extension_lines: 2 + usize::from(disambiguate),
                arc_side: Some((radius_mm - source_radius_mm).signum()),
            },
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
        let Self { center, radius_mm, direction, placement, nominal_mm, line_style } = *self;
        let tip = std::array::from_fn(|i| center[i] + direction[i] * radius_mm);
        let delta: [f64; 2] = std::array::from_fn(|i| placement[i] - tip[i]);
        let advance = delta[0] * direction[0] + delta[1] * direction[1];
        let lateral = direction[0] * delta[1] - direction[1] * delta[0];
        let gap = text_gap_mm(text_style.height_mm);
        let arrow_length = style.arrow_length_mm;
        let text = format!("R{}", length_text(nominal_mm));
        let label_width = face.measure_width_mm(&text, text_style.height_mm, text_style.width_factor);
        let outward = line_style != RadiusStyle::Jogged && (advance >= 0.0 || radius_mm <= arrow_length);
        let sign = if outward { 1.0 } else { -1.0 };
        let ray = direction.map(|coordinate| coordinate * sign);
        let at = |distance| std::array::from_fn(|i| tip[i] + distance * ray[i]);

        let readable = if ray[0] < 0.0 || (ray[0] == 0.0 && ray[1] < 0.0) { -1.0 } else { 1.0 };
        let along = ray.map(|coordinate| coordinate * readable);
        let needs_shelf = straight_number_needs_shelf(along) || (line_style == RadiusStyle::Short && lateral.abs() > text_style.height_mm);
        let needed = arrow_length + if needs_shelf && line_style == RadiusStyle::Short { gap } else { label_width + 2.0 * gap };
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
        let text_margin = label_width / 2.0 + gap;
        let label_center = if span > 2.0 * text_margin { at(offset.clamp(arrow_length + text_margin, run - text_margin)) } else { middle };
        let shelf_side = if lateral == 0.0 { 1.0 } else { lateral.signum() * sign * readable };
        let number = DimensionNumber {
            label: PlacedText {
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
            slide_along_line: false,
            arc_mark: false,
            needs_shelf,
        };
        DimensionLayout { number, extension_lines: 0, arrows: [Some(arrow), None] }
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
    fn layout(
        self,
        style: DimensionStyle,
        width_mm: f64,
        text_style: &TextStyle,
        face: &FontFace,
        strokes: &mut Vec<Stroke<'static>>,
        number: CircularNumber,
    ) -> DimensionLayout {
        let CircularNumber { text, extension_lines, arc_side } = number;
        let Self { center, radius_mm, start_rad, sweep_rad } = self;
        let point = |angle, radius| circular_point(center, angle, radius);
        let angles = [start_rad, start_rad + sweep_rad];
        let middle_angle = start_rad + sweep_rad / 2.0;
        let middle = point(middle_angle, radius_mm);
        let span = radius_mm * sweep_rad;
        let length = style.arrow_length_mm;
        let outside = span <= 2.0 * length;
        let trim = if outside { 0.0 } else { length / radius_mm };
        strokes.push(Stroke {
            geometry: Geometry::Arc { center, radius_mm, start_rad: start_rad + trim, sweep_rad: sweep_rad - 2.0 * trim },
            width_mm,
            dash_mm: &[],
            dash_phase_mm: 0.0,
            round_caps: false,
        });
        let arrows = std::array::from_fn(|index| {
            let angle = angles[index];
            let tip = point(angle, radius_mm);
            let inward = if index == 0 { 1.0 } else { -1.0 };
            let (base, along, run) = if outside {
                let (sin, cos) = libm::sincos(angle);
                let along = [sin * inward, -cos * inward];
                let at = |distance| std::array::from_fn(|i| tip[i] + along[i] * distance);
                line_segment(strokes, tip, at(1.5 * length), width_mm);
                (at(length), along, length)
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
        let gap = text_gap_mm(text_style.height_mm);
        let angle_deg = libm::atan2(along[1], along[0]).to_degrees();
        let number = DimensionNumber {
            label: PlacedText {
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
            slide_along_line: false,
            arc_mark: arc_side.is_some(),
            needs_shelf: angle_deg.abs() >= 60.0,
        };
        DimensionLayout { number, extension_lines, arrows }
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
    pub arrows: [Option<ArrowClearance>; 2],
}

/// A number ready to place once all non-breakable drawing strokes are known.
pub struct DimensionNumber {
    label: PlacedText,
    middle: [f64; 2],
    along: [f64; 2],
    span: f64,
    stagger_side: f64,
    shelf_side: f64,
    slide_along_line: bool,
    arc_mark: bool,
    needs_shelf: bool,
}

impl DimensionNumber {
    pub fn with_stagger(mut self, side: f64) -> Self {
        self.stagger_side = side;
        self
    }

    /// Keep the dimension line fixed. Move just the number, adding a shelf when needed.
    pub fn place(
        self,
        face: &FontFace,
        width_mm: f64,
        frame: SheetRect,
        solid: &[Stroke<'_>],
        annotations: &mut Vec<Stroke<'static>>,
        masks: &mut Vec<SheetClearance>,
    ) -> Option<PlacedText> {
        let Self { mut label, middle, along, span, stagger_side, shelf_side, slide_along_line, arc_mark, needs_shelf } = self;
        let gap = text_gap_mm(label.style.height_mm);
        let mut mask = SheetClearance::for_text(&label, face)?;
        let mark = arc_mark.then(|| {
            let half_sweep = std::f64::consts::FRAC_PI_6;
            let radius_mm = label.width_mm.min(label.style.height_mm);
            let peak = mask.bounds[1][1] + radius_mm * (1.0 - libm::cos(half_sweep));
            mask.bounds[1][1] = peak + gap / 2.0 + width_mm / 2.0;
            (label.width_mm / 2.0, peak - radius_mm, half_sweep, radius_mm)
        });
        let draw_mark = |mask: &SheetClearance, annotations: &mut Vec<Stroke<'static>>| {
            if let Some((x, y, half_sweep, radius_mm)) = mark {
                annotations.push(Stroke {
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
        let baseline_gap = gap.max(-mask.bounds[0][1] + (gap + width_mm) / 2.0);
        for (coordinate, normal) in label.anchor.iter_mut().zip(normal) {
            *coordinate += normal * (baseline_gap - gap);
        }
        let mut spans = Vec::new();
        let clear = |mask: &SheetClearance, annotations: &[Stroke<'_>], spans: &mut Vec<[f64; 2]>| {
            mask.inside(frame)
                && !masks.iter().any(|other| mask.overlaps(other))
                && !solid.iter().chain(annotations).any(|stroke| mask.crosses(stroke, spans))
        };
        let diameter = libm::hypot(frame.w, frame.h);
        // Bound the number of candidates even for profiles with very small lettering.
        let step = gap.max(diameter / 512.0);
        let room = (span - label.width_mm) / 2.0 - gap;
        if room >= 0.0 && !needs_shelf {
            let limit = if slide_along_line { room.min(diameter) } else { 0.0 };
            let preferred = (label.width_mm / 2.0 + gap).min(limit) * stagger_side;
            let stagger = (preferred != 0.0).then_some(preferred);
            for offset in stagger.into_iter().chain(offsets(limit, step)) {
                let anchor = std::array::from_fn(|i| label.anchor[i] + along[i] * offset);
                let candidate = SheetClearance { anchor, ..mask };
                if clear(&candidate, annotations, &mut spans) {
                    draw_mark(&candidate, annotations);
                    masks.push(candidate);
                    label.anchor = anchor;
                    return Some(label);
                }
            }
        }

        label.style.angle_deg = 0.0;
        let mask = SheetClearance { sin: 0.0, cos: 1.0, ..mask };
        let rise = label.style.height_mm;
        let max_offset = if slide_along_line { (span / 2.0).min(diameter) } else { 0.0 };
        let shelf_length = label.width_mm + 2.0 * gap;
        let tangent = (span / 4.0).min(gap);
        for level in [1.0, 2.0, 3.0, -1.0, -2.0, -3.0] {
            let side = (shelf_side * level).signum();
            let normal_offset = rise * side;
            let [dx, dy]: [f64; 2] = std::array::from_fn(|i| normal[i] * normal_offset + along[i] * tangent);
            // Steepen the leader to 45° on the sheet while preserving its direction.
            let vertical = if dy == 0.0 { side } else { dy.signum() };
            let horizontal = dx.signum();
            let height = rise * f64::abs(level);
            for offset in offsets(max_offset, step) {
                let from: [f64; 2] = std::array::from_fn(|i| middle[i] + along[i] * offset);
                let knee = [from[0] + horizontal * height, from[1] + vertical * height];
                for direction in [horizontal, -horizontal] {
                    let end = [knee[0] + direction * shelf_length, knee[1]];
                    let anchor = [knee[0].min(end[0]) + gap, knee[1] + baseline_gap];
                    let candidate = SheetClearance { anchor, ..mask };
                    let shelf = [line_stroke(from, knee, width_mm), line_stroke(knee, end, width_mm)];
                    if clear(&candidate, annotations, &mut spans)
                        && shelf
                            .iter()
                            .all(|stroke| !candidate.crosses(stroke, &mut spans) && !masks.iter().any(|mask| mask.crosses(stroke, &mut spans)))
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
        None
    }
}

// GOST 2.307-2011, figures 32 and 33. The reading direction points right or straight up.
fn straight_number_needs_shelf([x, y]: [f64; 2]) -> bool {
    y < 0.0 && -y >= x * libm::sqrt(3.0)
}

fn offsets(limit: f64, step: f64) -> impl Iterator<Item = f64> {
    std::iter::once(0.0).chain((1..=(limit / step).ceil() as usize).flat_map(move |i| {
        let offset = (i as f64 * step).min(limit);
        [offset, -offset]
    }))
}

fn line_segment(strokes: &mut Vec<Stroke<'static>>, from: [f64; 2], to: [f64; 2], width_mm: f64) {
    strokes.push(line_stroke(from, to, width_mm));
}

fn line_stroke(from: [f64; 2], to: [f64; 2], width_mm: f64) -> Stroke<'static> {
    Stroke { geometry: Geometry::Line { from, to }, width_mm, dash_mm: &[], dash_phase_mm: 0.0, round_caps: false }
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
    fn for_text(label: &PlacedText, face: &FontFace) -> Option<Self> {
        let padding = text_gap_mm(label.style.height_mm) / 2.0;
        let [min, max] = face.ink_bounds_mm(&label.text, &label.style)?;
        let (sin, cos) = libm::sincos(label.style.angle_deg.to_radians());
        Some(Self { anchor: label.anchor, sin, cos, bounds: [min.map(|x| x - padding), max.map(|x| x + padding)] })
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
        let label = number.place(face, 0.35, frame, &[], &mut strokes, &mut Vec::new()).unwrap();
        (strokes, label)
    }

    #[test]
    fn radius_shelves_follow_the_shaded_sector_of_straight_dimensions() {
        let fonts = FontStore::load_dirs(&[std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fonts")]).unwrap();
        let style = TextStyle::gost_regular(3.5);
        let face = fonts.resolve_style(&style).unwrap();
        let frame = SheetRect { x: -100.0, y: -100.0, w: 200.0, h: 200.0 };
        assert!(straight_number_needs_shelf([1.0, -libm::sqrt(3.0)]));

        for (angle, shelf_rise) in [(-56.0_f64, None), (-65.0, Some(1.0)), (-72.0, Some(-1.0)), (-89.0, Some(-1.0)), (70.0, None), (90.0, None)] {
            let (sin, cos) = libm::sincos(angle.to_radians());
            for line_style in [RadiusStyle::Short, RadiusStyle::Center, RadiusStyle::Jogged] {
                let line = RadiusLine {
                    center: [0.0; 2],
                    radius_mm: 50.0,
                    direction: [cos, sin],
                    placement: [15.0 * cos - sin, 15.0 * sin + cos],
                    nominal_mm: 50.0,
                    line_style,
                };
                let mut strokes = Vec::new();
                let layout = line.layout(DimensionStyle::default(), 0.25, &style, face, &mut strokes);
                let before = strokes.len();
                let label = layout.number.place(face, 0.25, frame, &[], &mut strokes, &mut Vec::new()).unwrap();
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
        };
        let mut strokes = Vec::new();
        let layout = line.layout(DimensionStyle::default(), 0.25, &style, face, &mut strokes);
        let Geometry::Line { from: before, to: after } = strokes[0].geometry else { panic!("expected the jog") };
        let Geometry::Line { from: knee, to: apparent } = strokes[1].geometry else { panic!("expected the tail") };
        assert_eq!(before[0], after[0]);
        assert_eq!(after, knee);
        assert_eq!(knee[1], apparent[1]);
        assert_ne!(apparent, line.center);
        assert_eq!(layout.arrows.into_iter().flatten().count(), 1);
        let frame = SheetRect { x: -100.0, y: -100.0, w: 200.0, h: 200.0 };
        let label = layout.number.place(face, 0.25, frame, &[], &mut strokes, &mut Vec::new()).unwrap();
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
        let label = layout.number.place(face, 0.25, frame, &[], &mut strokes, &mut Vec::new()).unwrap();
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
        };
        let mut strokes = Vec::new();
        let DimensionLayout { number, .. } =
            dimension.line().unwrap().layout([DimensionEnd::Arrow; 2], DimensionStyle::default(), 0.35, &style, face, &mut strokes);
        let original = layout(LinearDimension { ..dimension }).1.anchor;
        let line = |x| line_stroke([x, 15.0], [x, 45.0], 0.35);
        let contour = [line(30.0)];
        strokes.push(line(34.0));
        let mut masks = Vec::new();
        let label = number.place(face, 0.35, frame, &contour, &mut strokes, &mut masks).unwrap();
        assert_eq!(label.style.angle_deg, 0.0);
        assert_eq!(label.anchor[1], original[1]);
        assert!(label.anchor[0] < original[0]);
        assert_eq!(strokes.len(), 6);
        assert!(contour.iter().chain(&strokes).all(|stroke| !masks[0].crosses(stroke, &mut Vec::new())));

        let mut strokes = Vec::new();
        let DimensionLayout { number, .. } =
            dimension.line().unwrap().layout([DimensionEnd::Arrow; 2], DimensionStyle::default(), 0.35, &style, face, &mut strokes);
        let contour = [line_stroke([5.0, 28.0], [55.0, 28.0], 0.7)];
        let label = number.place(face, 0.35, frame, &contour, &mut strokes, &mut Vec::new()).unwrap();
        assert!(label.anchor[1] > original[1]);
        assert_eq!(strokes.len(), 7);
    }

    #[test]
    fn short_dimensions_put_arrow_bases_outside_the_extension_lines() {
        let (strokes, label) = layout(LinearDimension {
            anchors: [[8.0, 10.0], [9.0, 14.0]],
            direction: LinearDirection::Vertical,
            placement: [12.0, 0.0],
            nominal_mm: 12.34,
        });
        assert_eq!(label.text, "12,34");
        assert_eq!(label.style.angle_deg, 0.0);
        assert_eq!(strokes.len(), 9);
        assert!(matches!(strokes[0].geometry, Geometry::Line { from: [8.0, 10.0], to: [13.75, 10.0] }));
        assert!(matches!(strokes[1].geometry, Geometry::Line { from: [9.0, 14.0], to: [13.75, 14.0] }));
        assert!(matches!(strokes[2].geometry, Geometry::Line { from: [12.0, 10.0], to: [12.0, 14.0] }));
        assert!(matches!(strokes[3].geometry, Geometry::Line { from: [12.0, 6.25], to: [12.0, 7.5] }));
        assert!(matches!(strokes[4].geometry, Geometry::Line { from: [12.0, 16.5], to: [12.0, 17.75] }));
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
        });
        assert_eq!(strokes.len(), 5);
        assert!(matches!(strokes[2].geometry, Geometry::Line { from: [12.5, 12.0], to: [15.5, 12.0] }));
    }

    #[test]
    fn aligned_dimensions_follow_the_segment_and_keep_paper_sizes() {
        for end in [[12.0, 16.0], [6.0, 8.0]] {
            let (strokes, label) =
                layout(LinearDimension { anchors: [end, [0.0, 0.0]], direction: LinearDirection::Aligned, placement: [4.0, -3.0], nominal_mm: 40.0 });
            assert_eq!(label.text, "40");
            assert_eq!(label.style.height_mm, 3.5);
            assert!(label.style.angle_deg > 53.0 && label.style.angle_deg < 54.0);
            let Geometry::Triangle { points } = strokes[3].geometry else { panic!("expected an arrowhead") };
            for ([x, y], [expected_x, expected_y]) in points.into_iter().zip([[4.0, -3.0], [5.9, -1.3], [5.1, -0.7]]) {
                assert!((x - expected_x).abs() < 1e-12 && (y - expected_y).abs() < 1e-12);
            }
        }
    }
}
