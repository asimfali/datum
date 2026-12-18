//! Section hatching on paper according to GOST 2.306-68.
//!
//! Regions are polygons in sheet millimetres (`+Y` up). One call uses a single hatch angle,
//! a single paper step and one grid phase across all regions. Line clipping is a deterministic
//! even-odd scanline pass in rotated coordinates; masks around texts and dimension numbers are
//! subtracted from the resulting segments.

use std::f64::consts::PI;

use crate::font::FontStore;
use crate::pdf::Geometry;
use crate::sheet::{HatchStyle, PlacedText};

/// Angular slack when checking whether a hatch direction coincides with a contour edge.
const ANGLE_TOLERANCE_DEG: f64 = 1.0;

/// A material region on paper: one outer ring and any enclosed holes, counterclockwise or not.
#[derive(Clone, Debug, PartialEq)]
pub struct HatchRegion {
    pub outer: Vec<[f64; 2]>,
    pub holes: Vec<Vec<[f64; 2]>>,
}

fn region_rings(region: &HatchRegion) -> impl Iterator<Item = &[[f64; 2]]> {
    let outer = (region.outer.len() >= 3).then_some(region.outer.as_slice()).into_iter();
    outer.chain(region.holes.iter().filter(|hole| hole.len() >= 3).map(Vec::as_slice))
}

/// Hatch lines or solid narrow-wall triangles for all `regions`, in paper millimetres.
///
/// One angle, one paper step and one grid phase are shared by all regions: the phase is anchored
/// at the minimum projection of all region vertices onto the hatch normal, so grid lines are
/// `base + k * step_mm` independently of region order. `masks` are `[min_x, min_y, max_x, max_y]`
/// rectangles of sheet texts and dimension numbers; each is expanded by `style.text_gap_mm`
/// before line segments are trimmed. Solid narrow fills are not trimmed by text masks.
pub fn hatch_regions(regions: &[HatchRegion], style: &HatchStyle, masks: &[[f64; 4]]) -> Vec<Geometry> {
    if regions.is_empty() || !style.valid() {
        return Vec::new();
    }
    let valid_indices: Vec<usize> = (0..regions.len()).filter(|&index| regions[index].outer.len() >= 3).collect();
    if valid_indices.is_empty() {
        return Vec::new();
    }
    let mut angle_deg = style.angle_deg;
    if edge_matches_angle(regions, &valid_indices, normalized_angle(angle_deg)) {
        let sign = if style.angle_deg < 0.0 { -1.0 } else { 1.0 };
        let candidate = sign * 30.0;
        angle_deg = if edge_matches_angle(regions, &valid_indices, normalized_angle(candidate)) { sign * 60.0 } else { candidate };
    }
    let rad = angle_deg * PI / 180.0;
    let (sin, cos) = libm::sincos(rad);
    let along_axis = [cos, sin];
    let normal = [-sin, cos];
    let Some(base) = valid_indices
        .iter()
        .flat_map(|&index| region_rings(&regions[index]))
        .flat_map(|ring| ring.iter())
        .filter(|point| point[0].is_finite() && point[1].is_finite())
        .map(|point| dot(*point, normal))
        .min_by(f64::total_cmp)
    else {
        return Vec::new();
    };

    let gap = style.text_gap_mm;
    let expanded_masks: Vec<[f64; 4]> = masks
        .iter()
        .filter_map(|&[min_x, min_y, max_x, max_y]| {
            [min_x, min_y, max_x, max_y].into_iter().all(f64::is_finite).then_some([min_x - gap, min_y - gap, max_x + gap, max_y + gap])
        })
        .collect();

    let keys: Vec<_> = regions.iter().map(region_key).collect();
    let mut order = valid_indices;
    order.sort_by(|&a, &b| keys[a].cmp(&keys[b]).then_with(|| a.cmp(&b)));

    let mut out = Vec::new();
    for index in order {
        let region = &regions[index];
        let narrow = style.narrow_fill_mm > 0.0 && material_width_estimate(region).is_some_and(|width| width < style.narrow_fill_mm);
        if narrow {
            narrow_fill(region, &mut out);
        } else {
            hatch_region_lines(region, base, style.step_mm, along_axis, normal, &expanded_masks, &mut out);
        }
    }
    out
}

/// Axis-aligned ink bounds of sheet texts for hatching masks, without panics when a font is
/// missing: the fallback is the measured width and nominal text height. Empty and blank strings
/// produce no mask.
pub fn text_masks<'a>(texts: impl IntoIterator<Item = &'a PlacedText>, fonts: &FontStore) -> Vec<[f64; 4]> {
    let mut out = Vec::new();
    for text in texts {
        if text.text.trim().is_empty() {
            continue;
        }
        let bounds = fonts.resolve_style(&text.style).ok().and_then(|face| face.ink_bounds_mm(&text.text, &text.style)).unwrap_or_else(|| {
            let width = if text.width_mm.is_finite() { text.width_mm.max(0.0) } else { 0.0 };
            let height = if text.style.height_mm.is_finite() { text.style.height_mm.max(0.0) } else { 0.0 };
            [[0.0, 0.0], [width, height]]
        });
        push_text_mask(&mut out, text, bounds);
    }
    out
}

/// Nominal masks from placement metrics only, for previews without font lookup. Empty and blank
/// strings produce no mask.
pub fn nominal_text_masks<'a>(texts: impl IntoIterator<Item = &'a PlacedText>) -> Vec<[f64; 4]> {
    let mut out = Vec::new();
    for text in texts {
        if text.text.trim().is_empty() {
            continue;
        }
        let width = if text.width_mm.is_finite() { text.width_mm.max(0.0) } else { 0.0 };
        let height = if text.style.height_mm.is_finite() { text.style.height_mm.max(0.0) } else { 0.0 };
        push_text_mask(&mut out, text, [[0.0, 0.0], [width, height]]);
    }
    out
}

fn push_text_mask(out: &mut Vec<[f64; 4]>, text: &PlacedText, [[lo_x, lo_y], [hi_x, hi_y]]: [[f64; 2]; 2]) {
    let angle = if text.style.angle_deg.is_finite() { text.style.angle_deg * PI / 180.0 } else { 0.0 };
    let (sin, cos) = libm::sincos(angle);
    let [origin_x, origin_y] = text.anchor;
    let corners = [[lo_x, lo_y], [hi_x, lo_y], [hi_x, hi_y], [lo_x, hi_y]].map(|[x, y]| [origin_x + x * cos - y * sin, origin_y + x * sin + y * cos]);
    if corners.iter().flatten().any(|value| !value.is_finite()) {
        return;
    }
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for [x, y] in corners {
        min_x = min_x.min(x);
        min_y = min_y.min(y);
        max_x = max_x.max(x);
        max_y = max_y.max(y);
    }
    out.push([min_x, min_y, max_x, max_y]);
}

fn normalized_angle(value: f64) -> f64 {
    let mut deg = value % 180.0;
    if deg < 0.0 {
        deg += 180.0;
    }
    if deg >= 180.0 {
        deg -= 180.0;
    }
    if deg == 0.0 { 0.0 } else { deg }
}

fn line_angle_deg(dx: f64, dy: f64) -> f64 {
    normalized_angle(libm::atan2(dy, dx) * 180.0 / PI)
}

fn angles_match(a: f64, b: f64) -> bool {
    let diff = (a - b).abs();
    let diff = if diff > 90.0 { 180.0 - diff } else { diff };
    diff <= ANGLE_TOLERANCE_DEG
}

fn edge_matches_angle(regions: &[HatchRegion], indices: &[usize], angle: f64) -> bool {
    for &region_index in indices {
        let region = &regions[region_index];
        for ring in region_rings(region) {
            for index in 0..ring.len() {
                let a = ring[index];
                let b = ring[(index + 1) % ring.len()];
                let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
                if dx == 0.0 && dy == 0.0 {
                    continue;
                }
                if angles_match(line_angle_deg(dx, dy), angle) {
                    return true;
                }
            }
        }
    }
    false
}

fn region_key(region: &HatchRegion) -> (Vec<[u64; 2]>, Vec<Vec<[u64; 2]>>) {
    let ring_key = |ring: &[[f64; 2]]| {
        let mut bits: Vec<[u64; 2]> = ring.iter().map(|p| [p[0].to_bits(), p[1].to_bits()]).collect();
        bits.sort_unstable();
        bits
    };
    let outer = ring_key(&region.outer);
    let mut holes: Vec<_> = region.holes.iter().filter(|hole| hole.len() >= 3).map(|hole| ring_key(hole)).collect();
    holes.sort_unstable();
    (outer, holes)
}

fn dot(p: [f64; 2], axis: [f64; 2]) -> f64 {
    p[0] * axis[0] + p[1] * axis[1]
}

/// Half-open scanline intersections along the hatch `along_axis` at fixed `across`.
fn scanline_intersections(rings: &[&[[f64; 2]]], across: f64, along_axis: [f64; 2], normal: [f64; 2], intersections: &mut Vec<f64>) {
    intersections.clear();
    for ring in rings {
        for index in 0..ring.len() {
            let a = ring[index];
            let b = ring[(index + 1) % ring.len()];
            let a_across = dot(a, normal);
            let b_across = dot(b, normal);
            if (a_across <= across && b_across > across) || (b_across <= across && a_across > across) {
                let a_along = dot(a, along_axis);
                let b_along = dot(b, along_axis);
                let along = if across == a_across {
                    a_along
                } else if across == b_across {
                    b_along
                } else {
                    let t = (across - a_across) / (b_across - a_across);
                    a_along + (b_along - a_along) * t
                };
                intersections.push(along);
            }
        }
    }
}

/// Smallest positive material interval across scanlines dropped midway between consecutive vertex
/// projections on every unique normalized edge normal. Returns `None` for degenerate regions.
fn material_width_estimate(region: &HatchRegion) -> Option<f64> {
    if region.outer.len() < 3 {
        return None;
    }
    let rings: Vec<&[[f64; 2]]> = region_rings(region).collect();
    let mut directions: Vec<[f64; 2]> = Vec::new();
    for ring in &rings {
        for index in 0..ring.len() {
            let a = ring[index];
            let b = ring[(index + 1) % ring.len()];
            let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
            if dx == 0.0 && dy == 0.0 {
                continue;
            }
            let length = libm::hypot(dx, dy);
            if !length.is_finite() || length == 0.0 {
                continue;
            }
            let mut nx = dy / length;
            let mut ny = -dx / length;
            if ny < 0.0 || (ny == 0.0 && nx < 0.0) {
                nx = -nx;
                ny = -ny;
            }
            if nx == 0.0 {
                nx = 0.0;
            }
            if ny == 0.0 {
                ny = 0.0;
            }
            directions.push([nx, ny]);
        }
    }
    directions.sort_by(|a, b| a[0].total_cmp(&b[0]).then_with(|| a[1].total_cmp(&b[1])));
    directions.dedup();
    let mut minimum: Option<f64> = None;
    let mut projections = Vec::new();
    let mut intersections = Vec::new();
    for normal in directions {
        let along_axis = [-normal[1], normal[0]];
        projections.clear();
        for ring in &rings {
            for point in *ring {
                if !point[0].is_finite() || !point[1].is_finite() {
                    return None;
                }
                projections.push(dot(*point, normal));
            }
        }
        projections.sort_by(|a, b| a.total_cmp(b));
        for pair in projections.windows(2) {
            let (lo, hi) = (pair[0], pair[1]);
            if lo.total_cmp(&hi) != std::cmp::Ordering::Less {
                continue;
            }
            let across = lo + (hi - lo) * 0.5;
            scanline_intersections(&rings, across, along_axis, normal, &mut intersections);
            intersections.sort_by(|a, b| a.total_cmp(b));
            for &[start, end] in intersections.as_chunks::<2>().0 {
                if end.total_cmp(&start) == std::cmp::Ordering::Greater {
                    let width = end - start;
                    if width.is_finite() && width > 0.0 {
                        minimum = Some(match minimum {
                            Some(current) => current.min(width),
                            None => width,
                        });
                    }
                }
            }
        }
    }
    minimum
}

#[allow(clippy::too_many_arguments)]
fn hatch_region_lines(
    region: &HatchRegion,
    base: f64,
    step: f64,
    along_axis: [f64; 2],
    normal: [f64; 2],
    masks: &[[f64; 4]],
    out: &mut Vec<Geometry>,
) {
    let rings: Vec<&[[f64; 2]]> = region_rings(region).collect();
    let mut min_across = f64::INFINITY;
    let mut max_across = f64::NEG_INFINITY;
    for ring in &rings {
        for point in *ring {
            let across = dot(*point, normal);
            if !across.is_finite() {
                return;
            }
            min_across = min_across.min(across);
            max_across = max_across.max(across);
        }
    }
    if !min_across.is_finite() || !max_across.is_finite() {
        return;
    }
    let first = libm::ceil((min_across - base) / step);
    let last = libm::floor((max_across - base) / step);
    if !first.is_finite() || !last.is_finite() || first > last {
        return;
    }
    let first = first as i64;
    let last = last as i64;
    let mut intersections = Vec::new();
    for k in first..=last {
        let across = base + k as f64 * step;
        scanline_intersections(&rings, across, along_axis, normal, &mut intersections);
        intersections.sort_by(|a, b| a.total_cmp(b));
        for &[lo, hi] in intersections.as_chunks::<2>().0 {
            if hi.total_cmp(&lo) != std::cmp::Ordering::Greater {
                continue;
            }
            let point = |along: f64| [along_axis[0] * along + normal[0] * across, along_axis[1] * along + normal[1] * across];
            let segment = [point(lo), point(hi)];
            if masks.is_empty() {
                if segment[0] != segment[1] {
                    out.push(Geometry::Line { from: segment[0], to: segment[1] });
                }
                continue;
            }
            for piece in subtract_masks(segment, masks) {
                if piece[0] != piece[1] {
                    out.push(Geometry::Line { from: piece[0], to: piece[1] });
                }
            }
        }
    }
}

fn subtract_masks(segment: [[f64; 2]; 2], masks: &[[f64; 4]]) -> Vec<[[f64; 2]; 2]> {
    let mut cuts = Vec::new();
    for &[min_x, min_y, max_x, max_y] in masks {
        if let Some((lo, hi)) = clip_segment_rect(segment, [min_x, min_y, max_x, max_y])
            && hi > lo
        {
            cuts.push((lo, hi));
        }
    }
    if cuts.is_empty() {
        return vec![segment];
    }
    cuts.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));
    let mut merged: Vec<(f64, f64)> = Vec::with_capacity(cuts.len());
    for (lo, hi) in cuts {
        if let Some(last) = merged.last_mut()
            && lo <= last.1
        {
            if hi > last.1 {
                last.1 = hi;
            }
        } else {
            merged.push((lo, hi));
        }
    }
    let [a, b] = segment;
    let at = |t: f64| [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t];
    let mut out = Vec::new();
    let mut cursor = 0.0;
    for (lo, hi) in merged {
        if lo > cursor {
            let from = at(cursor);
            let to = at(lo);
            if from != to {
                out.push([from, to]);
            }
        }
        if hi > cursor {
            cursor = hi;
        }
    }
    if cursor < 1.0 {
        let from = at(cursor);
        let to = b;
        if from != to {
            out.push([from, to]);
        }
    }
    out
}

/// Liang-Barsky parameter interval `[t0, t1]` of `segment` inside an axis-aligned rectangle.
fn clip_segment_rect(segment: [[f64; 2]; 2], [min_x, min_y, max_x, max_y]: [f64; 4]) -> Option<(f64, f64)> {
    let [a, b] = segment;
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let mut t0: f64 = 0.0;
    let mut t1: f64 = 1.0;
    for (p, q) in [(-dx, a[0] - min_x), (dx, max_x - a[0]), (-dy, a[1] - min_y), (dy, max_y - a[1])] {
        if p == 0.0 {
            if q < 0.0 {
                return None;
            }
            continue;
        }
        let r = q / p;
        if p < 0.0 {
            if r > t1 {
                return None;
            }
            if r > t0 {
                t0 = r;
            }
        } else {
            if r < t0 {
                return None;
            }
            if r < t1 {
                t1 = r;
            }
        }
    }
    (t0 <= t1).then_some((t0, t1))
}

fn narrow_fill(region: &HatchRegion, out: &mut Vec<Geometry>) {
    let rings: Vec<&[[f64; 2]]> = region_rings(region).collect();
    let mut xs = Vec::new();
    for ring in &rings {
        for [x, y] in *ring {
            if !x.is_finite() || !y.is_finite() {
                return;
            }
            xs.push(*x);
        }
    }
    xs.sort_by(|a, b| a.total_cmp(b));
    xs.dedup_by(|a, b| *a == *b);
    if xs.len() < 2 {
        return;
    }
    for pair in xs.windows(2) {
        let x0 = pair[0];
        let x1 = pair[1];
        if x1.total_cmp(&x0) != std::cmp::Ordering::Greater {
            continue;
        }
        let mid = x0 + (x1 - x0) * 0.5;
        let mut hits: Vec<(f64, [f64; 2], [f64; 2])> = Vec::new();
        for ring in &rings {
            for index in 0..ring.len() {
                let a = ring[index];
                let b = ring[(index + 1) % ring.len()];
                if (a[0] <= mid && b[0] > mid) || (b[0] <= mid && a[0] > mid) {
                    let t = (mid - a[0]) / (b[0] - a[0]);
                    let y = a[1] + (b[1] - a[1]) * t;
                    hits.push((y, a, b));
                }
            }
        }
        hits.sort_by(|a, b| a.0.total_cmp(&b.0));
        let edge_y = |a: [f64; 2], b: [f64; 2], x: f64| a[1] + (b[1] - a[1]) * (x - a[0]) / (b[0] - a[0]);
        for &[low, high] in hits.as_chunks::<2>().0 {
            if high.0.total_cmp(&low.0) != std::cmp::Ordering::Greater {
                continue;
            }
            let points =
                [[x0, edge_y(low.1, low.2, x0)], [x1, edge_y(low.1, low.2, x1)], [x1, edge_y(high.1, high.2, x1)], [x0, edge_y(high.1, high.2, x0)]];
            let mut polygon: Vec<[f64; 2]> = Vec::with_capacity(4);
            for point in points {
                if polygon.last().is_none_or(|last| *last != point) {
                    polygon.push(point);
                }
            }
            if polygon.len() >= 2 && polygon.first() == polygon.last() {
                polygon.pop();
            }
            if polygon.len() < 3 {
                continue;
            }
            for index in 1..polygon.len() - 1 {
                push_triangle(polygon[0], polygon[index], polygon[index + 1], out);
            }
        }
    }
}

fn push_triangle(a: [f64; 2], b: [f64; 2], c: [f64; 2], out: &mut Vec<Geometry>) {
    let twice_area = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
    if twice_area == 0.0 || !twice_area.is_finite() {
        return;
    }
    let mut points = [a, b, c];
    if twice_area < 0.0 {
        points.swap(1, 2);
    }
    out.push(Geometry::Triangle { points });
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::path::PathBuf;

    use crate::font::{FontStore, TextStyle};
    use crate::sheet::{Align, DrawingElement};

    use super::*;

    fn rect(min_x: f64, min_y: f64, max_x: f64, max_y: f64) -> Vec<[f64; 2]> {
        vec![[min_x, min_y], [max_x, min_y], [max_x, max_y], [min_x, max_y]]
    }

    fn region(min_x: f64, min_y: f64, max_x: f64, max_y: f64) -> HatchRegion {
        HatchRegion { outer: rect(min_x, min_y, max_x, max_y), holes: Vec::new() }
    }

    fn style(angle_deg: f64, step_mm: f64) -> HatchStyle {
        HatchStyle { angle_deg, step_mm, narrow_fill_mm: 0.0, text_gap_mm: 0.0 }
    }

    fn lines(geometry: &[Geometry]) -> Vec<[[f64; 2]; 2]> {
        geometry
            .iter()
            .filter_map(|item| match *item {
                Geometry::Line { from, to } => Some([from, to]),
                Geometry::Triangle { .. } => None,
                Geometry::Arc { .. } => None,
            })
            .collect()
    }

    fn line_angles(geometry: &[Geometry]) -> Vec<f64> {
        let mut angles: Vec<f64> = lines(geometry).into_iter().map(|[a, b]| line_angle_deg(b[0] - a[0], b[1] - a[1])).collect();
        angles.sort_by(f64::total_cmp);
        angles
    }

    fn assert_line_angle(geometry: &[Geometry], expected: f64) {
        let angles = line_angles(geometry);
        assert!(!angles.is_empty());
        for angle in angles {
            assert!((angle - expected).abs() < 1e-6, "{angle} != {expected}: {:?}", lines(geometry));
        }
    }

    fn signed_area(points: [[f64; 2]; 3]) -> f64 {
        ((points[0][0] * (points[1][1] - points[2][1]))
            + (points[1][0] * (points[2][1] - points[0][1]))
            + (points[2][0] * (points[0][1] - points[1][1])))
            / 2.0
    }

    fn triangle_area(geometry: &[Geometry]) -> f64 {
        geometry
            .iter()
            .filter_map(|item| match *item {
                Geometry::Triangle { points } => Some(signed_area(points)),
                _ => None,
            })
            .sum()
    }

    fn segment_enters_rect(segment: [[f64; 2]; 2], [min_x, min_y, max_x, max_y]: [f64; 4]) -> bool {
        if let Some((lo, hi)) = clip_segment_rect(segment, [min_x, min_y, max_x, max_y])
            && hi > lo
        {
            const STEPS: [f64; 3] = [0.25, 0.5, 0.75];
            return STEPS.iter().any(|&s| {
                let t = lo + (hi - lo) * s;
                let x = segment[0][0] + (segment[1][0] - segment[0][0]) * t;
                let y = segment[0][1] + (segment[1][1] - segment[0][1]) * t;
                x > min_x && x < max_x && y > min_y && y < max_y
            });
        }
        false
    }

    #[test]
    fn default_angle_draws_forty_five_degree_lines() {
        let geometry = hatch_regions(&[region(0.0, 0.0, 20.0, 20.0)], &style(45.0, 4.0), &[]);
        assert_line_angle(&geometry, 45.0);
    }

    #[test]
    fn parallel_edge_switches_from_45_to_30_and_then_to_60_keeping_sign() {
        // Diamond with +45 degree edges: 45 coincides, 30 does not.
        let diamond = HatchRegion { outer: vec![[10.0, 0.0], [20.0, 10.0], [10.0, 20.0], [0.0, 10.0]], holes: Vec::new() };
        assert_line_angle(&hatch_regions(&[diamond], &style(45.0, 4.0), &[]), 30.0);

        // A contour with both +45 and +30 edges: both base candidates coincide, so use 60.
        let mixed = HatchRegion {
            outer: vec![[0.0, 0.0], [20.0, 0.0], [30.0, 10.0], [30.0 + 20.0 * libm::cos(30.0 * PI / 180.0), 20.0], [0.0, 20.0]],
            holes: Vec::new(),
        };
        assert_line_angle(&hatch_regions(std::slice::from_ref(&mixed), &style(45.0, 4.0), &[]), 60.0);

        // Negative angle keeps its sign: -45 -> -30 (normalized 150), then -60 (normalized 120).
        let negative_diamond = HatchRegion { outer: vec![[0.0, 10.0], [10.0, 0.0], [20.0, 10.0], [10.0, 20.0]], holes: Vec::new() };
        assert_line_angle(&hatch_regions(&[negative_diamond], &style(-45.0, 4.0), &[]), 150.0);
        let negative_mixed = HatchRegion { outer: mixed.outer.iter().map(|[x, y]| [*x, -y]).collect(), holes: Vec::new() };
        assert_line_angle(&hatch_regions(&[negative_mixed], &style(-45.0, 4.0), &[]), 120.0);
    }

    #[test]
    fn angle_tolerance_switches_at_one_degree() {
        let slanted = |angle_deg: f64| {
            let rad = angle_deg * PI / 180.0;
            let (sin, cos) = libm::sincos(rad);
            HatchRegion {
                outer: vec![[10.0, 10.0], [10.0 + 20.0 * cos, 10.0 + 20.0 * sin], [10.0 + 20.0 * cos, 30.0], [10.0, 30.0]],
                holes: Vec::new(),
            }
        };
        assert_line_angle(&hatch_regions(&[slanted(45.9)], &style(45.0, 4.0), &[]), 30.0);
        assert_line_angle(&hatch_regions(&[slanted(46.1)], &style(45.0, 4.0), &[]), 45.0);
    }

    #[test]
    fn step_is_measured_on_paper() {
        let geometry = hatch_regions(&[region(0.0, 0.0, 40.0, 40.0)], &style(45.0, 2.5), &[]);
        let segments = lines(&geometry);
        assert!(segments.len() > 4);
        // Project onto the hatch normal and compare adjacent grid lines.
        let normal = [-libm::sin(45.0 * PI / 180.0), libm::cos(45.0 * PI / 180.0)];
        let mut levels: Vec<f64> = segments.iter().map(|[a, _]| a[0] * normal[0] + a[1] * normal[1]).collect();
        levels.sort_by(f64::total_cmp);
        levels.dedup_by(|a, b| (*a - *b).abs() < 1e-9);
        assert!(levels.len() >= 2);
        for pair in levels.windows(2) {
            assert!((pair[1] - pair[0] - 2.5).abs() < 1e-9, "{:?}", pair);
        }
    }

    #[test]
    fn regions_and_holes_clip_material_and_share_one_grid_phase() {
        let outer = rect(0.0, 0.0, 30.0, 20.0);
        let hole = rect(10.0, 5.0, 20.0, 15.0);
        let region_with_hole = HatchRegion { outer, holes: vec![hole] };
        let geometry = hatch_regions(&[region_with_hole], &style(45.0, 3.0), &[]);
        let segments = lines(&geometry);
        assert!(!segments.is_empty());
        for [a, b] in &segments {
            for t in [0.0, 0.25, 0.5, 0.75, 1.0] {
                let x = a[0] + (b[0] - a[0]) * t;
                let y = a[1] + (b[1] - a[1]) * t;
                let in_hole = x > 10.0 + 1e-9 && x < 20.0 - 1e-9 && y > 5.0 + 1e-9 && y < 15.0 - 1e-9;
                assert!(!in_hole, "segment enters hole: {a:?} -> {b:?}");
                assert!((-1e-9..=30.0 + 1e-9).contains(&x) && (-1e-9..=20.0 + 1e-9).contains(&y));
            }
        }
        assert!(segments.iter().all(|[a, b]| {
            let mid = [(a[0] + b[0]) * 0.5, (a[1] + b[1]) * 0.5];
            !(mid[0] > 10.0 && mid[0] < 20.0 && mid[1] > 5.0 && mid[1] < 15.0)
        }));

        // Two disjoint rectangles share the phase anchored at the global minimum.
        let left = region(0.0, 0.0, 10.0, 20.0);
        let right = region(25.0, 0.0, 35.0, 20.0);
        let together = hatch_regions(&[left.clone(), right.clone()], &style(45.0, 3.0), &[]);
        let reversed = hatch_regions(&[right.clone(), left.clone()], &style(45.0, 3.0), &[]);
        assert_eq!(lines(&together), lines(&reversed), "order of regions must not change output");
        assert_eq!(together.len(), reversed.len());
        let normal = [-libm::sin(45.0 * PI / 180.0), libm::cos(45.0 * PI / 180.0)];
        let base = left.outer.iter().chain(&right.outer).map(|p| p[0] * normal[0] + p[1] * normal[1]).min_by(f64::total_cmp).unwrap();
        let together_lines = lines(&together);
        assert!(together_lines.iter().any(|[a, _]| a[0] < 15.0) && together_lines.iter().any(|[a, _]| a[0] > 20.0));
        for [a, _] in together_lines {
            let level = a[0] * normal[0] + a[1] * normal[1];
            let k = (level - base) / 3.0;
            assert!((k - k.round()).abs() < 1e-9, "level {level} off the shared grid from {base}");
        }
    }

    #[test]
    fn narrow_regions_fill_with_ccw_triangles_and_wider_regions_hatch() {
        let narrow = region(0.0, 0.0, 1.5, 10.0);
        let mut style_narrow = style(45.0, 2.5);
        style_narrow.narrow_fill_mm = 2.0;
        let filled = hatch_regions(std::slice::from_ref(&narrow), &style_narrow, &[]);
        assert!(!filled.is_empty());
        assert!(filled.iter().all(|item| matches!(item, Geometry::Triangle { .. })), "narrow region must only produce triangles");
        let area = triangle_area(&filled);
        assert!((area - 15.0).abs() < 1e-9, "area {area}");
        for item in &filled {
            if let Geometry::Triangle { points } = *item {
                assert!(signed_area(points) > 0.0, "triangles are counterclockwise");
            }
        }

        for width in [2.0, 3.0, 4.0] {
            let hatched = hatch_regions(&[region(0.0, 0.0, width, 10.0)], &style_narrow, &[]);
            assert!(!hatched.is_empty());
            assert!(hatched.iter().all(|item| matches!(item, Geometry::Line { .. })), "{width} mm wall stays hatched");
        }

        let hole = region(0.0, 0.0, 1.5, 10.0);
        let mut with_hole = hole;
        with_hole.holes.push(rect(0.25, 2.0, 0.75, 4.0));
        let filled = hatch_regions(&[with_hole], &style_narrow, &[]);
        let area = triangle_area(&filled);
        assert!((area - (15.0 - 0.5 * 2.0)).abs() < 1e-9, "hole removed from narrow fill: {area}");

        let mut disabled = style_narrow;
        disabled.narrow_fill_mm = 0.0;
        let lines_only = hatch_regions(&[narrow], &disabled, &[]);
        assert!(lines_only.iter().all(|item| matches!(item, Geometry::Line { .. })));

        let very_narrow = hatch_regions(&[region(0.0, 0.0, 0.25, 10.0)], &style_narrow, &[]);
        assert!(very_narrow.iter().all(|item| matches!(item, Geometry::Triangle { .. })));
        assert!((triangle_area(&very_narrow) - 2.5).abs() < 1e-9);

        // A 45-degree thin strip and a thin ring have wide AABBs but narrow material.
        let rad = 45.0 * PI / 180.0;
        let (sin, cos) = libm::sincos(rad);
        let (length, width) = (20.0, 1.5);
        let strip = HatchRegion {
            outer: vec![
                [0.0, 0.0],
                [length * cos, length * sin],
                [length * cos - width * sin, length * sin + width * cos],
                [-width * sin, width * cos],
            ],
            holes: Vec::new(),
        };
        let filled = hatch_regions(std::slice::from_ref(&strip), &style_narrow, &[]);
        assert!(!filled.is_empty());
        assert!(filled.iter().all(|item| matches!(item, Geometry::Triangle { .. })), "slanted narrow strip must fill");
        assert!((triangle_area(&filled) - length * width).abs() < 1e-9, "strip area {}", triangle_area(&filled));

        let ring = HatchRegion { outer: rect(-10.0, -10.0, 10.0, 10.0), holes: vec![rect(-9.0, -9.0, 9.0, 9.0)] };
        let filled = hatch_regions(std::slice::from_ref(&ring), &style_narrow, &[]);
        assert!(!filled.is_empty());
        assert!(filled.iter().all(|item| matches!(item, Geometry::Triangle { .. })), "thin ring must fill");
        assert!((triangle_area(&filled) - (20.0 * 20.0 - 18.0 * 18.0)).abs() < 1e-9, "ring area {}", triangle_area(&filled));

        let thin_ring_wide = HatchRegion { outer: rect(-10.0, -10.0, 10.0, 10.0), holes: vec![rect(-7.0, -7.0, 7.0, 7.0)] };
        let hatched = hatch_regions(&[thin_ring_wide], &style_narrow, &[]);
        assert!(!hatched.is_empty());
        assert!(hatched.iter().all(|item| matches!(item, Geometry::Line { .. })), "3 mm ring stays hatched");

        let mut skipped = HatchRegion { outer: vec![[0.0, 0.0], [5.0, 0.0]], holes: vec![rect(0.0, 0.0, 1.0, 1.0)] };
        skipped.outer.truncate(2);
        assert!(hatch_regions(&[skipped], &style_narrow, &[]).is_empty(), "degenerate outer is skipped");
    }

    #[test]
    fn text_mask_breaks_segments_with_gap_and_keeps_outside_pieces() {
        let region = region(0.0, 0.0, 40.0, 30.0);
        let mask = [15.0, 10.0, 25.0, 20.0];
        let mut style_gap = style(45.0, 2.0);
        style_gap.text_gap_mm = 1.5;
        let with_mask = hatch_regions(std::slice::from_ref(&region), &style_gap, &[mask]);
        let without = hatch_regions(&[region], &style_gap, &[]);
        let length = |geometry: &[Geometry]| lines(geometry).iter().map(|[a, b]| libm::hypot(b[0] - a[0], b[1] - a[1])).sum::<f64>();
        assert!(length(&with_mask) < length(&without), "mask must remove interior length");
        assert!(!lines(&with_mask).is_empty());
        let expanded = [13.5, 8.5, 26.5, 21.5];
        for segment in lines(&with_mask) {
            assert!(!segment_enters_rect(segment, expanded), "segment {segment:?} enters mask {expanded:?}");
        }
        let outside = lines(&with_mask).iter().any(|[a, b]| {
            let mid = [(a[0] + b[0]) * 0.5, (a[1] + b[1]) * 0.5];
            mid[0] < expanded[0] || mid[0] > expanded[2] || mid[1] < expanded[1] || mid[1] > expanded[3]
        });
        assert!(outside, "outside remnants must remain");
    }

    #[test]
    fn result_is_deterministic_and_independent_of_region_order() {
        let a = region(0.0, 0.0, 12.0, 9.0);
        let b = HatchRegion { outer: rect(20.0, 4.0, 34.0, 22.0), holes: vec![rect(24.0, 8.0, 30.0, 16.0)] };
        let narrow = region(40.0, 0.0, 41.0, 12.0);
        let masks = [[1.0, 1.0, 5.0, 5.0], [23.0, 10.0, 26.0, 12.0]];
        let style = HatchStyle { angle_deg: 45.0, step_mm: 2.5, narrow_fill_mm: 2.0, text_gap_mm: 1.0 };
        let first = hatch_regions(&[a.clone(), b.clone(), narrow.clone()], &style, &masks);
        let repeated = hatch_regions(&[a.clone(), b.clone(), narrow.clone()], &style, &masks);
        let reversed = hatch_regions(&[narrow, b, a], &style, &masks);
        let encode = |geometry: &[Geometry]| -> Vec<[u64; 8]> {
            geometry
                .iter()
                .filter_map(|item| match *item {
                    Geometry::Line { from, to } => Some([from[0].to_bits(), from[1].to_bits(), to[0].to_bits(), to[1].to_bits(), 0, 0, 0, 0]),
                    Geometry::Triangle { points } => Some([
                        points[0][0].to_bits(),
                        points[0][1].to_bits(),
                        points[1][0].to_bits(),
                        points[1][1].to_bits(),
                        points[2][0].to_bits(),
                        points[2][1].to_bits(),
                        1,
                        0,
                    ]),
                    Geometry::Arc { .. } => None,
                })
                .collect()
        };
        assert_eq!(encode(&first), encode(&repeated));
        assert_eq!(encode(&first), encode(&reversed));
    }

    #[test]
    fn text_masks_rotate_ink_bounds_and_handle_empty_input() {
        let empty = text_masks(std::iter::empty(), &FontStore::default());
        assert!(empty.is_empty());

        let style = TextStyle {
            font: "missing".into(),
            slant: crate::font::Slant::Regular,
            bold: false,
            height_mm: 4.0,
            width_factor: 1.0,
            min_width_factor: None,
            angle_deg: 90.0,
        };
        let text = PlacedText {
            element: DrawingElement::DimensionText,
            text: "10".into(),
            anchor: [5.0, 7.0],
            width_mm: 10.0,
            style: style.clone(),
            align: Align::Left,
            compressed: false,
        };
        assert_eq!(text_masks([&text], &FontStore::default()).len(), 1);
        let mut blank = text.clone();
        blank.text = "   \t".into();
        assert!(text_masks([&blank], &FontStore::default()).is_empty());
        assert!(nominal_text_masks([&blank]).is_empty());
        let mut empty_text = text.clone();
        empty_text.text.clear();
        assert!(text_masks([&empty_text], &FontStore::default()).is_empty());

        let masks = text_masks([&text], &FontStore::default());
        assert_eq!(masks.len(), 1);
        let [min_x, min_y, max_x, max_y] = masks[0];
        assert!((min_x - 1.0).abs() < 1e-9, "{masks:?}");
        assert!((max_x - 5.0).abs() < 1e-9, "{masks:?}");
        assert!((min_y - 7.0).abs() < 1e-9, "{masks:?}");
        assert!((max_y - 17.0).abs() < 1e-9, "{masks:?}");
        assert_eq!(nominal_text_masks([&text]), masks);

        let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let root = crate_dir.parent().unwrap().parent().unwrap();
        let fonts = FontStore::load_dirs(&[root.join("fonts")]).unwrap();
        let mut real = text;
        real.text = "АБ".into();
        real.style.font = crate::font::DEFAULT_FONT_FAMILY.into();
        real.style.angle_deg = 0.0;
        real.style.height_mm = 3.5;
        real.width_mm = 8.0;
        let face = fonts.resolve_style(&real.style).unwrap();
        let ink = face.ink_bounds_mm(&real.text, &real.style).unwrap();
        let masks = text_masks([&real], &fonts);
        assert_eq!(masks.len(), 1);
        let [min_x, min_y, max_x, max_y] = masks[0];
        assert_eq!(min_x, real.anchor[0] + ink[0][0]);
        assert_eq!(min_y, real.anchor[1] + ink[0][1]);
        assert_eq!(max_x, real.anchor[0] + ink[1][0]);
        assert_eq!(max_y, real.anchor[1] + ink[1][1]);
    }
}
