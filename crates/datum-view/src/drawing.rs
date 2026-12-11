//! Paper preview of the same laid-out drawing exported to PDF.

use std::collections::BTreeMap;
use std::sync::Arc;

use datum_brep::TopoId;
use datum_drawing::font::FontStore;
use datum_drawing::pdf::Geometry;
use datum_model::drawing::DrawingPage;
use egui::{Color32, Pos2, Stroke};

use crate::canvas::Canvas;

const INK: Color32 = Color32::from_rgb(26, 30, 35);
pub(crate) const SELECTED: Color32 = Color32::from_rgb(225, 106, 32);

pub type PreviewResult = Arc<Result<Preview, String>>;

/// The evaluated drawing nodes and their inputs used by the current preview.
#[derive(Default)]
pub struct Cache {
    values: Vec<(TopoId, Option<datum_graph::ValueRef>)>,
    preview: Option<PreviewResult>,
}

impl Cache {
    pub fn update(&mut self, session: &datum_model::Session) -> PreviewResult {
        let nodes = session.graph().nodes();
        let evaluated = &session.evaluation().results;
        let values: Vec<_> = nodes
            .iter()
            .enumerate()
            .filter(|(_, node)| matches!(node.op, datum_ops::Op::DrawingSheet { .. }))
            .flat_map(|(index, node)| std::iter::once(index).chain(node.inputs.iter().map(|&input| input as usize)))
            .map(|index| (nodes[index].id, evaluated[index].as_ref().ok().cloned()))
            .collect();
        if let Some(preview) = &self.preview
            && preview.is_ok()
            && values.iter().all(|(_, value)| value.is_some())
            && values.len() == self.values.len()
            && values.iter().zip(&self.values).all(|((id, value), (old_id, old_value))| {
                id == old_id
                    && match (value, old_value) {
                        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                        (None, None) => true,
                        _ => false,
                    }
            })
        {
            return preview.clone();
        }
        let preview = Arc::new(Preview::new(session));
        self.values = values;
        self.preview = Some(preview.clone());
        preview
    }
}

#[derive(Default)]
pub(crate) struct DrawingView {
    canvas: Canvas,
    sheet: Option<(usize, [f64; 2])>,
}

pub struct Preview {
    pub pages: Vec<DrawingPage>,
    fonts: FontStore,
}

impl Preview {
    pub fn new(session: &datum_model::Session) -> Result<Self, String> {
        let (pages, fonts) = session.drawing_pages()?;
        Ok(Self { pages, fonts })
    }

    /// Paints a sheet and reports a click on a contour's source topology.
    pub fn show(&self, ui: &mut egui::Ui, view: &mut DrawingView, index: usize, selected: impl Fn(TopoId) -> bool) -> Option<TopoId> {
        let page = &self.pages[index];
        let size = page.sheet.size_mm;
        let (rect, response) = ui.allocate_exact_size(ui.available_size().max(egui::Vec2::splat(1.0)), egui::Sense::click_and_drag());
        if view.sheet != Some((index, size)) || !view.canvas.adjusted || response.double_clicked() {
            view.canvas.fit(size, rect);
            view.sheet = Some((index, size));
        }
        let fit = view.canvas.fit_scale;
        view.canvas.navigate(ui, &response, fit / 16.0..=fit * 32.0);
        let scale = view.canvas.scale as f32;
        let point = |p| view.canvas.screen(rect, p);
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 0.0, ui.visuals().extreme_bg_color);
        painter.rect_filled(egui::Rect::from_two_pos(point([0.0, 0.0]), point(size)), 0.0, Color32::WHITE);
        let pointer = (response.clicked() && !response.double_clicked()).then(|| response.interact_pointer_pos()).flatten();
        let mut pick = None;
        let mut distance = 6.0_f32.powi(2);
        for line in &page.sheet.lines {
            painter.line_segment([point(line.from), point(line.to)], Stroke::new(line.width_mm as f32 * scale, INK));
        }
        for (index, stroke) in page.strokes.iter().enumerate() {
            let source = page.sources.get(index).copied().flatten();
            let ink = if source.is_some_and(&selected) { SELECTED } else { INK };
            let pen = Stroke::new(stroke.width_mm as f32 * scale, ink);
            let points = match stroke.geometry {
                Geometry::Triangle { points } => {
                    painter.add(egui::Shape::convex_polygon(points.map(point).to_vec(), ink, Stroke::NONE));
                    continue;
                }
                Geometry::Line { from, to } => vec![point(from), point(to)],
                Geometry::Arc { center, radius_mm, start_rad, sweep_rad } => arc_points(center, radius_mm, start_rad, sweep_rad, point),
            };
            if let (Some(pointer), Some(id)) = (pointer, source) {
                let near = path_distance_sq(pointer, &points);
                if near < distance {
                    pick = Some(id);
                    distance = near;
                }
            }
            if stroke.dash_mm.is_empty() {
                painter.add(egui::Shape::line(points, pen));
            } else {
                dash(&painter, &points, pen, stroke.dash_mm, scale);
            }
        }
        let mut families = BTreeMap::new();
        for text in &page.sheet.texts {
            let Ok(face) = self.fonts.resolve_style(&text.style) else { continue };
            let family = families.entry(face.hash().0).or_insert_with(|| crate::fonts::project_family(ui.ctx(), face));
            if let Some(family) = family {
                crate::fonts::paint_placed(&painter, face, family.clone(), text, point(text.anchor), scale, INK);
            }
        }
        pick
    }
}

fn dash(painter: &egui::Painter, points: &[Pos2], pen: Stroke, pattern: &[f64], scale: f32) {
    let mut index = 0;
    let mut remaining = pattern[0] as f32 * scale;
    for pair in points.windows(2) {
        let segment = pair[1] - pair[0];
        let length = segment.length();
        let mut at = 0.0;
        while at < length {
            let step = remaining.min(length - at);
            if index % 2 == 0 && step > 0.0 {
                painter.line_segment([pair[0] + (at / length) * segment, pair[0] + ((at + step) / length) * segment], pen);
            }
            at += step;
            remaining -= step;
            if remaining <= 0.0 {
                index = (index + 1) % pattern.len();
                remaining = pattern[index] as f32 * scale;
            }
        }
    }
}

/// Samples an arc for display and hit testing.
pub(crate) fn arc_points(center: [f64; 2], radius: f64, start: f64, sweep: f64, point: impl Fn([f64; 2]) -> Pos2) -> Vec<Pos2> {
    let count = libm::ceil(sweep.abs() / std::f64::consts::TAU * 64.0).max(2.0) as u32;
    (0..=count)
        .map(|i| {
            let (sin, cos) = libm::sincos(start + sweep * f64::from(i) / f64::from(count));
            point([center[0] + radius * cos, center[1] + radius * sin])
        })
        .collect()
}

pub(crate) fn path_distance_sq(at: Pos2, path: &[Pos2]) -> f32 {
    path.windows(2)
        .map(|p| {
            let segment = p[1] - p[0];
            let length = segment.length_sq();
            let t = if length > 0.0 { ((at - p[0]).dot(segment) / length).clamp(0.0, 1.0) } else { 0.0 };
            at.distance_sq(p[0] + t * segment)
        })
        .fold(f32::INFINITY, f32::min)
}
