//! The flat pattern pane (D161): a blank drawn flat, as the turret press cuts it, moved and zoomed
//! by the mouse as a sketch is.

use datum_brep::TopoId;
use datum_ops::{Flat, FlatPiece};

use crate::canvas::Canvas;

/// What the pane looks at: the blank's point in the middle, pixels per millimetre, and the blank
/// it was fitted to (fitted again when another is shown).
#[derive(Default)]
pub struct FlatView {
    canvas: Canvas,
    fitted: Option<[u8; 32]>,
    /// The flat shown, by its feature, when there are several.
    pub chosen: Option<String>,
}

const LINE: egui::Color32 = egui::Color32::from_rgb(24, 26, 30);
/// The bend lines, guides: faint, dashed.
const BEND: egui::Color32 = egui::Color32::from_rgb(120, 130, 150);
const OVERLAP: egui::Color32 = egui::Color32::from_rgba_premultiplied(200, 40, 40, 110);
const PAPER: egui::Color32 = egui::Color32::from_rgb(250, 250, 248);

impl FlatView {
    /// Draws `flat` filling `ui`, and takes the mouse: a right or middle drag moves it, the wheel
    /// zooms about the cursor, a double click fits it.
    pub fn show(&mut self, ui: &mut egui::Ui, flat: &Flat, selected: impl Fn(TopoId) -> bool) -> Option<TopoId> {
        let (rect, r) = ui.allocate_exact_size(ui.available_size(), egui::Sense::click_and_drag());
        if self.fitted != Some(flat.hash) || r.double_clicked() {
            self.canvas.fit(flat.size.into(), rect);
            self.fitted = Some(flat.hash);
        }
        self.canvas.navigate(ui, &r, f64::MIN_POSITIVE..=f64::MAX);
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 0.0, PAPER);
        let screen = |q| self.canvas.screen(rect, q);
        // Where the blank lies on itself: under the lines, so they stay read.
        for [a, b] in &flat.overlaps {
            let rect = egui::Rect::from_two_pos(screen([a.x, a.y]), screen([b.x, b.y])).expand(3.0);
            painter.rect_filled(rect, 0.0, OVERLAP);
        }
        let pointer = r.clicked().then(|| r.interact_pointer_pos()).flatten();
        let pick = paint(&painter, flat, screen, (LINE, BEND), pointer, selected);
        painter.text(
            rect.left_bottom() + egui::vec2(8.0, -8.0),
            egui::Align2::LEFT_BOTTOM,
            format!("{:.1} × {:.1}", flat.size.x, flat.size.y),
            egui::FontId::proportional(13.0),
            LINE,
        );
        pick
    }
}

/// Draws a blank and resolves a click against the same paths that are displayed.
fn paint(
    painter: &egui::Painter,
    flat: &Flat,
    screen: impl Fn([f64; 2]) -> egui::Pos2,
    (ink, bend): (egui::Color32, egui::Color32),
    pointer: Option<egui::Pos2>,
    selected: impl Fn(TopoId) -> bool,
) -> Option<TopoId> {
    use std::f64::consts::TAU;

    let point = |p: datum_math::Vec2| screen([p.x, p.y]);
    let piece = |piece: &FlatPiece| match *piece {
        FlatPiece::Line(a, b) => vec![point(a), point(b)],
        FlatPiece::Arc { center, radius, start, end } => {
            let sweep = (end - start).rem_euclid(TAU);
            crate::drawing::arc_points([center.x, center.y], radius, start, if sweep == 0.0 { TAU } else { sweep }, &screen)
        }
        FlatPiece::Circle { center, radius } => crate::drawing::arc_points([center.x, center.y], radius, 0.0, TAU, &screen),
        FlatPiece::Polyline(ref pts) => pts.iter().copied().map(point).collect(),
        FlatPiece::Spline { degree, ref control_points, .. } => FlatPiece::sample_spline(degree, control_points, 12).into_iter().map(point).collect(),
    };
    let mut pick = None;
    let mut distance = 36.0;
    let mut path = |points: Vec<_>, source, guide| {
        if let (Some(at), Some(id)) = (pointer, source) {
            let near = crate::drawing::path_distance_sq(at, &points);
            if near < distance {
                pick = Some(id);
                distance = near;
            }
        }
        let colour = if source.is_some_and(&selected) {
            crate::drawing::SELECTED
        } else if guide {
            bend
        } else {
            ink
        };
        if guide {
            crate::draw::dashed(painter, &points, egui::Stroke::new(1.0, colour), 7.0, 4.0);
        } else {
            painter.add(egui::Shape::line(points, egui::Stroke::new(1.2, colour)));
        }
    };
    for (index, &[a, b]) in flat.bends.iter().enumerate() {
        path(vec![point(a), point(b)], flat.bend_ids.get(index).copied(), true);
    }
    for (index, curve) in flat.bend_curves.iter().enumerate() {
        path(piece(curve), flat.bend_curve_id(index), true);
    }
    for (index, curve) in flat.pieces.iter().enumerate() {
        path(piece(curve), flat.ids.get(index).copied(), false);
    }
    pick
}

/// The paper and the blank faint beneath a sketch drawn on it, seen as the sketch's camera does.
pub fn paint_under(painter: &egui::Painter, rect: egui::Rect, flat: &Flat, camera: &crate::camera::SketchCamera) {
    painter.rect_filled(rect, 0.0, PAPER);
    let h = f64::from(rect.height());
    let screen = |q: [f64; 2]| {
        let (x, y) = camera.offset(q, h);
        rect.center() + egui::vec2(x as f32, y as f32)
    };
    paint(painter, flat, screen, (LINE.gamma_multiply(0.35), BEND.gamma_multiply(0.6)), None, |_| false);
}
