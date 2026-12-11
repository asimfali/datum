//! Linear dimension geometry shared by drawing preview and PDF export.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::font::{FontFace, TextStyle};
use crate::pdf::{Geometry, Stroke};
use crate::sheet::{Align, DimensionArrow, DimensionStyle, PlacedText};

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

pub fn extension_overrun_mm(text_height_mm: f64) -> f64 {
    (text_height_mm / 2.0).clamp(1.0, 5.0)
}

pub fn text_gap_mm(text_height_mm: f64) -> f64 {
    text_height_mm / 3.0
}

impl LinearDimension {
    /// Appends extension lines, a dimension line and arrowheads. Returns the label, or
    /// `None` when the anchors have no separation in the selected direction.
    pub fn layout(
        &self,
        style: DimensionStyle,
        width_mm: f64,
        text_style: &TextStyle,
        face: &FontFace,
        strokes: &mut Vec<Stroke<'static>>,
    ) -> Option<PlacedText> {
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
                (delta.map(|v| v / length), length)
            }
        };
        if span == 0.0 || !span.is_finite() {
            return None;
        }
        // Use coordinates along and across the dimension line, relative to the first anchor.
        let normal = [-along[1], along[0]];
        let normal_coordinate = |p: [f64; 2]| (p[0] - a[0]) * normal[0] + (p[1] - a[1]) * normal[1];
        let level = normal_coordinate(self.placement);
        let point = |x: f64, y: f64| [a[0] + x * along[0] + y * normal[0], a[1] + x * along[1] + y * normal[1]];
        let mut line = |from, to| {
            if from != to {
                line_segment(strokes, from, to, width_mm);
            }
        };

        let overrun = extension_overrun_mm(text_style.height_mm);
        for (x, anchor, anchor_level) in [(0.0, a, 0.0), (span, b, normal_coordinate(b))] {
            let end = if level < anchor_level { level - overrun } else { level + overrun };
            line(anchor, point(x, end));
        }

        let length = style.arrow_length_mm;
        let outside = span < 2.0 * length;
        let base = if outside { -length } else { length };
        if outside {
            line(point(0.0, level), point(span, level));
            line(point(base - length / 2.0, level), point(base, level));
            line(point(span - base, level), point(span - base + length / 2.0, level));
        } else {
            line(point(base, level), point(span - base, level));
        }

        let text = format!("{:.2}", self.nominal_mm).trim_end_matches('0').trim_end_matches('.').replace('.', ",");
        let width_mm = face.measure_width_mm(&text, text_style.height_mm, text_style.width_factor);
        let gap = text_gap_mm(text_style.height_mm);
        let angle_deg = libm::atan2(along[1], along[0]).to_degrees();
        // GOST 2.307-2011, figures 32, 33 and 36: use a horizontal shelf when the
        // number cannot sit between the extension lines or in the shaded angular sector.
        let (anchor, angle_deg) = if width_mm + 2.0 * gap > span || (-90.0..=-60.0).contains(&angle_deg) {
            let middle = point(span / 2.0, level);
            let knee = point(span / 2.0 + (span / 4.0).min(gap), level + overrun.max(text_style.height_mm));
            let side = if knee[0] < middle[0] { -1.0 } else { 1.0 };
            let end = [knee[0] + side * (width_mm + 2.0 * gap), knee[1]];
            line(middle, knee);
            line(knee, end);
            ([knee[0].min(end[0]) + gap, knee[1] + gap], 0.0)
        } else {
            (point((span - width_mm) / 2.0, level + gap), angle_deg)
        };

        let half_width = style.arrow_width_mm / 2.0;
        for (tip, base) in [(0.0, base), (span, span - base)] {
            let points = [point(tip, level), point(base, level - half_width), point(base, level + half_width)];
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
        }

        Some(PlacedText {
            text,
            anchor,
            width_mm,
            style: TextStyle { bold: style.bold, angle_deg, ..text_style.clone() },
            align: Align::Center,
            compressed: false,
        })
    }
}

fn line_segment(strokes: &mut Vec<Stroke<'static>>, from: [f64; 2], to: [f64; 2], width_mm: f64) {
    strokes.push(Stroke { geometry: Geometry::Line { from, to }, width_mm, dash_mm: &[], dash_phase_mm: 0.0, round_caps: false });
}

/// Clearance around a dimension number, in its rotated text coordinates.
pub struct DimensionTextClearance {
    anchor: [f64; 2],
    sin: f64,
    cos: f64,
    bounds: [[f64; 2]; 2],
}

impl DimensionTextClearance {
    pub fn new(label: &PlacedText, face: &FontFace) -> Option<Self> {
        let padding = (text_gap_mm(label.style.height_mm) + label.style.bold_stroke_mm()) / 2.0;
        let [min, max] = face.ink_bounds_mm(&label.text, &label.style)?;
        let (sin, cos) = libm::sincos(label.style.angle_deg.to_radians());
        Some(Self { anchor: label.anchor, sin, cos, bounds: [min.map(|x| x - padding), max.map(|x| x + padding)] })
    }

    fn local(&self, [x, y]: [f64; 2]) -> [f64; 2] {
        let [x, y] = [x - self.anchor[0], y - self.anchor[1]];
        [x * self.cos + y * self.sin, y * self.cos - x * self.sin]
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

/// Emits the visible fragments of a centerline and keeps the dash phase through its gaps.
pub fn break_centerline<'a>(stroke: Stroke<'a>, labels: &[DimensionTextClearance], mut emit: impl FnMut(Stroke<'a>)) {
    let mut hidden = Vec::new();
    for label in labels {
        label.hidden_spans(stroke.geometry, stroke.width_mm, &mut hidden);
    }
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
    for [lo, hi] in hidden {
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
        let text_style = TextStyle::gost_regular(3.5);
        let mut strokes = Vec::new();
        let label = dimension.layout(DimensionStyle::default(), 0.35, &text_style, fonts.resolve_style(&text_style).unwrap(), &mut strokes).unwrap();
        (strokes, label)
    }

    #[test]
    fn a_rotated_number_breaks_a_curved_centerline_in_both_sweep_directions() {
        let (sin, cos) = libm::sincos(std::f64::consts::FRAC_PI_4);
        let clearance = DimensionTextClearance { anchor: [10.0, 0.0], sin, cos, bounds: [[-1.5, -2.0], [1.5, 2.0]] };
        for sign in [1.0, -1.0] {
            let mut fragments = Vec::new();
            let stroke = Stroke {
                geometry: Geometry::Arc { center: [0.0; 2], radius_mm: 10.0, start_rad: -sign, sweep_rad: 2.0 * sign },
                width_mm: 0.25,
                dash_mm: &[3.0, 2.0],
                dash_phase_mm: 0.0,
                round_caps: false,
            };
            break_centerline(stroke, std::slice::from_ref(&clearance), |fragment| fragments.push(fragment));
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
        assert!(matches!(strokes[7].geometry, Geometry::Triangle { points: [[12.0, 10.0], [12.5, 7.5], [11.5, 7.5]] }));
        assert!(matches!(strokes[8].geometry, Geometry::Triangle { points: [[12.0, 14.0], [12.5, 16.5], [11.5, 16.5]] }));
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
        let Geometry::Line { from, to: knee } = strokes[3].geometry else { panic!("expected a leader") };
        assert_eq!(from, [14.0, 12.0]);
        let Geometry::Line { from, to } = strokes[4].geometry else { panic!("expected a shelf") };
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
